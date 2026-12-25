//! The background worker that owns the catalog and the matcher.
//!
//! The UI thread only posts requests and copies finished results. Reading
//! directories, applying file changes and matching happen on one worker thread,
//! so the UI never waits on the filesystem or on Nucleo. Requests are
//! coalesced: only the newest project set and query are acted on, and a
//! result is published only if no request arrived while it was computed.

use crate::catalog::{Candidate, Catalog, Limits, Roots, concerns_a_project};
use notify::{Event, EventKind, RecommendedWatcher};
use nucleo::{
    Matcher, Nucleo,
    pattern::{CaseMatching, Normalization},
};
use retrowork_projects::OpenProject;
use std::{
    cmp::Reverse,
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Most matches copied to the UI per query.
pub(crate) const RESULT_LIMIT: usize = 200;
/// Longest query used, in characters.
const MAX_QUERY: usize = 1024;
/// How long a change waits for others before it is applied, so that a burst
/// of them is applied once.
const DEBOUNCE: Duration = Duration::from_millis(100);
/// How often the worker checks a running match when it has no notification.
const MATCH_POLL: Duration = Duration::from_millis(16);
/// Most changed paths remembered; more mean a full rescan.
const MAX_CHANGED_PATHS: usize = 10_000;

/// A file that matches a query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub file: Candidate,
    /// Which characters of its path match, in order. Higher positions belong to
    /// the name of its project, which follows the path after a space.
    pub letters: Vec<usize>,
}

/// The latest completed query. While `busy`, nothing else is meaningful.
#[derive(Debug, Default)]
pub(crate) struct Results {
    pub files: Vec<Found>,
    pub total: u32,
    pub matched: u32,
    pub busy: bool,
    /// Whether these are the files used last, because nothing is searched for.
    pub recent: bool,
    pub truncated: bool,
    pub errors: Vec<String>,
}

#[derive(Default)]
struct Request {
    projects: Vec<OpenProject>,
    include_generated: bool,
    query: String,
    /// The files used before, the last one first.
    recent: Arc<[PathBuf]>,
    /// Counts requests to read every project again.
    rescans: u64,
}

#[derive(Default)]
struct Changes {
    paths: BTreeSet<PathBuf>,
    /// Some changes may be missing, so everything must be read again.
    lost: bool,
    /// Everything must be read again, though no change was lost.
    rescan: bool,
    /// When the oldest unapplied change arrived.
    since: Option<Instant>,
}

impl Changes {
    fn touch(&mut self) {
        self.since.get_or_insert_with(Instant::now);
    }

    fn lose(&mut self) {
        self.lost = true;
        self.touch();
    }

    /// Remembers a changed path, or that too many changed to remember.
    fn add(&mut self, path: PathBuf) {
        if self.paths.contains(&path) {
            return;
        }
        if self.paths.len() >= MAX_CHANGED_PATHS {
            self.lose();
        } else {
            self.paths.insert(path);
            self.touch();
        }
    }

    /// How long until the changes may be applied; `None` when there are none.
    fn due_in(&self) -> Option<Duration> {
        self.since
            .map(|since| (since + DEBOUNCE).saturating_duration_since(Instant::now()))
    }

    /// Takes the changes once they have waited long enough.
    fn take_due(&mut self) -> Self {
        if self.due_in() == Some(Duration::ZERO) {
            std::mem::take(self)
        } else {
            Self::default()
        }
    }

    /// Gives back changes that could not be applied.
    fn restore(&mut self, unapplied: Self) {
        for path in unapplied.paths {
            self.add(path);
        }
        self.lost |= unapplied.lost;
        self.rescan |= unapplied.rescan;
        self.touch();
    }
}

struct Shared {
    request: Mutex<Request>,
    /// Advances whenever published results become outdated.
    revision: AtomicU64,
    /// Advances when the project set changes; ends any directory read in progress.
    projects: AtomicU64,
    stopped: AtomicBool,
    changes: Mutex<Changes>,
    /// Roots of the projects the worker holds, for dropping events that concern none.
    roots: Roots,
    /// How often the worker read files again or applied changes after a
    /// request; tests use it to show that idle events cause no work.
    #[cfg(test)]
    reads: AtomicU64,
    result: Mutex<(u64, Arc<Results>)>,
}

/// Makes the results published so far obsolete, as a changed file list does.
/// Returns the revision of the answer being computed: `seen` plus one, or
/// `seen` unchanged when a newer request arrived meanwhile, so that this
/// answer is never published for that request.
fn outdate(revision: &AtomicU64, seen: u64) -> u64 {
    match revision.compare_exchange(seen, seen + 1, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => seen + 1,
        Err(_) => seen,
    }
}

/// Remembers the paths a watcher reported that concern an open project, and
/// that some were missed when it reports an error or too many paths. Opening
/// or reading a file is not a change. Events for other files, such as those of
/// a busy parent directory, cost nothing and never cause a rescan.
fn record(shared: &Shared, event: notify::Result<Event>) {
    let roots = lock(&shared.roots);
    let mut changes = lock(&shared.changes);
    match event {
        Err(_) => changes.lose(),
        Ok(event) if matches!(event.kind, EventKind::Access(_)) => {}
        Ok(event) => {
            if event.need_rescan() {
                changes.lose();
            }
            for path in event.paths {
                if concerns_a_project(&roots, &path) {
                    changes.add(path);
                }
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Handle to the worker. Dropping it stops the worker without waiting for it.
pub(crate) struct Finder {
    shared: Arc<Shared>,
    wake: mpsc::SyncSender<()>,
}

impl Finder {
    /// Starts the worker. `changed` runs on the worker after each completed
    /// query; it must schedule a UI refresh without blocking.
    pub fn new(limits: Limits, changed: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        Self::start(limits, changed, true)
    }

    fn start(
        limits: Limits,
        changed: Arc<dyn Fn() + Send + Sync>,
        watch: bool,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            request: Mutex::new(Request::default()),
            revision: AtomicU64::new(0),
            projects: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            changes: Mutex::new(Changes::default()),
            roots: Roots::default(),
            #[cfg(test)]
            reads: AtomicU64::new(0),
            result: Mutex::new((0, Arc::default())),
        });
        let (wake, receive) = mpsc::sync_channel(1);
        let worker = Worker {
            shared: shared.clone(),
            receive,
            wake: wake.clone(),
            limits,
            changed,
            watch,
        };
        thread::Builder::new()
            .name("file-finder".into())
            .spawn(move || worker.run())?;
        Ok(Self { shared, wake })
    }

    /// Sets the open projects. Does nothing when nothing changed, so it can
    /// be called on every render. Candidates of closed projects stop being
    /// results immediately.
    pub fn set_projects(&self, projects: Vec<OpenProject>, include_generated: bool) {
        {
            let mut request = lock(&self.shared.request);
            if request.projects == projects && request.include_generated == include_generated {
                return;
            }
            request.projects = projects;
            request.include_generated = include_generated;
            self.shared.projects.fetch_add(1, Ordering::AcqRel);
            self.shared.revision.fetch_add(1, Ordering::AcqRel);
        }
        let _ = self.wake.try_send(());
    }

    /// Reads every project again, recovering from changes that were never reported.
    pub fn refresh(&self) {
        {
            let mut request = lock(&self.shared.request);
            request.rescans += 1;
            self.shared.projects.fetch_add(1, Ordering::AcqRel);
            self.shared.revision.fetch_add(1, Ordering::AcqRel);
        }
        let _ = self.wake.try_send(());
    }

    /// Sets the fuzzy pattern; smart case applies. Superseded queries are skipped.
    pub fn query(&self, text: &str) {
        self.search(text.chars().take(MAX_QUERY).collect(), None);
    }

    /// Clears the pattern. The answer then holds the files of `recent` that
    /// still exist, or all files if there are none. In later answers they come
    /// before the files that match as well as they do.
    pub fn start_over(&self, recent: Vec<PathBuf>) {
        self.search(String::new(), Some(recent.into()));
    }

    fn search(&self, query: String, recent: Option<Arc<[PathBuf]>>) {
        {
            let mut request = lock(&self.shared.request);
            let recent = recent.unwrap_or_else(|| request.recent.clone());
            if request.query == query && request.recent == recent {
                return;
            }
            request.query = query;
            request.recent = recent;
            self.shared.revision.fetch_add(1, Ordering::AcqRel);
        }
        let _ = self.wake.try_send(());
    }

    /// The latest results, or a busy marker while a request is being answered.
    /// Never waits for the worker.
    pub fn poll(&self) -> Arc<Results> {
        let result = lock(&self.shared.result);
        if result.0 == self.shared.revision.load(Ordering::Acquire) {
            result.1.clone()
        } else {
            Arc::new(Results {
                busy: true,
                ..Results::default()
            })
        }
    }
}

impl Drop for Finder {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.projects.fetch_add(1, Ordering::AcqRel);
        let _ = self.wake.try_send(());
    }
}

struct Worker {
    shared: Arc<Shared>,
    receive: mpsc::Receiver<()>,
    wake: mpsc::SyncSender<()>,
    limits: Limits,
    changed: Arc<dyn Fn() + Send + Sync>,
    watch: bool,
}

impl Worker {
    /// Reports changes to the worker as they happen.
    fn watcher(&self) -> Result<RecommendedWatcher, notify::Error> {
        let shared = self.shared.clone();
        let wake = self.wake.clone();
        notify::recommended_watcher(move |event| {
            record(&shared, event);
            let _ = wake.try_send(());
        })
    }

    fn run(self) {
        let shared = &self.shared;
        let wake = self.wake.clone();
        let matcher = Nucleo::new(
            nucleo::Config::DEFAULT.match_paths(),
            Arc::new(move || {
                let _ = wake.try_send(());
            }),
            Some(1),
            1,
        );
        let mut notice = None;
        let watcher = if self.watch {
            self.watcher()
                .map_err(|error| notice = Some(format!("Changes are not tracked: {error}")))
                .ok()
        } else {
            None
        };
        let mut catalog = Catalog::new(self.limits, matcher, watcher, shared.roots.clone());
        let mut marker = Matcher::new(nucleo::Config::DEFAULT.match_paths());
        if let Some(notice) = notice {
            catalog.note(notice);
        }
        let mut applied_projects = 0;
        let mut rescanned = 0;
        let mut query = String::new();
        let mut pending = false;
        loop {
            let wait = if pending {
                Some(MATCH_POLL)
            } else {
                lock(&shared.changes).due_in()
            };
            let woken = match wait {
                Some(wait) => self.receive.recv_timeout(wait),
                None => self
                    .receive
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            if let Err(mpsc::RecvTimeoutError::Disconnected) = woken {
                break;
            }
            if shared.stopped.load(Ordering::Acquire) {
                break;
            }
            let (request, mut revision, generation) = {
                let request = lock(&shared.request);
                let snapshot = Request {
                    projects: request.projects.clone(),
                    include_generated: request.include_generated,
                    query: request.query.clone(),
                    recent: request.recent.clone(),
                    rescans: request.rescans,
                };
                (
                    snapshot,
                    shared.revision.load(Ordering::Acquire),
                    shared.projects.load(Ordering::Acquire),
                )
            };
            let cancelled = || {
                shared.stopped.load(Ordering::Acquire)
                    || shared.projects.load(Ordering::Acquire) != generation
            };
            if applied_projects != generation {
                if !catalog.set_projects(&request.projects, request.include_generated, &cancelled) {
                    continue;
                }
                applied_projects = generation;
            }
            let mut changes = lock(&shared.changes).take_due();
            let mut read_again = false;
            if request.rescans != rescanned || changes.lost || changes.rescan {
                if !catalog.rescan(&cancelled) {
                    // A newer request interrupted it; the work stays due.
                    changes.rescan = true;
                    lock(&shared.changes).restore(changes);
                    continue;
                }
                if changes.lost {
                    catalog.note_lost();
                }
                rescanned = request.rescans;
                read_again = true;
                #[cfg(test)]
                shared.reads.fetch_add(1, Ordering::AcqRel);
            } else if !changes.paths.is_empty() {
                #[cfg(test)]
                shared.reads.fetch_add(1, Ordering::AcqRel);
                catalog.apply_changes(&changes.paths, &cancelled);
                if cancelled() {
                    lock(&shared.changes).restore(changes);
                    continue;
                }
            }
            if catalog.flush() || read_again {
                revision = outdate(&shared.revision, revision);
            }
            if query != request.query {
                catalog.matcher().pattern.reparse(
                    0,
                    &request.query,
                    CaseMatching::Smart,
                    Normalization::Smart,
                    false,
                );
                query = request.query;
            }
            pending = catalog.matcher().tick(0).running;
            // Wake-ups that changed nothing, such as events on other files,
            // must not make the UI draw again.
            let published = lock(&shared.result).0 == revision;
            if !pending && !published && revision == shared.revision.load(Ordering::Acquire) {
                let results = results(&mut catalog, &request.recent, &mut marker);
                *lock(&shared.result) = (revision, Arc::new(results));
                (self.changed)();
            }
        }
    }
}

/// What the matcher found. `marker` finds the letters that match. Of equally
/// good matches the files used last come first, then those with short paths.
fn results(catalog: &mut Catalog, recent: &[PathBuf], marker: &mut Matcher) -> Results {
    let recent: Vec<_> = (recent.iter())
        .filter_map(|path| catalog.file(path))
        .collect();
    let mut results = Results {
        truncated: catalog.truncated(),
        errors: catalog.errors(),
        ..Results::default()
    };
    let snapshot = catalog.matcher().snapshot();
    results.total = snapshot.item_count();
    let pattern = snapshot.pattern().column_pattern(0);
    if pattern.atoms.is_empty() && !recent.is_empty() {
        results.recent = true;
        results.matched = recent.len() as u32;
        let found = recent.into_iter().map(|file| Found {
            file,
            letters: Vec::new(),
        });
        results.files = found.collect();
        return results;
    }
    results.matched = snapshot.matched_item_count();
    let mut found: Vec<_> = snapshot
        .matched_items(..results.matched.min(RESULT_LIMIT as u32))
        .map(|item| {
            let mut letters = Vec::new();
            let score = pattern.indices(item.matcher_columns[0].slice(..), marker, &mut letters);
            letters.sort_unstable();
            letters.dedup();
            let used = recent.iter().position(|file| file == item.data);
            let found = Found {
                file: item.data.clone(),
                letters: letters.into_iter().map(|letter| letter as usize).collect(),
            };
            ((Reverse(score), used.unwrap_or(usize::MAX)), found)
        })
        .collect();
    found.sort_by_cached_key(|(rank, Found { file, .. })| {
        let length = file.relative.as_os_str().len();
        (*rank, length, file.relative.clone(), file.project.clone())
    });
    results.files = found.into_iter().map(|(_, found)| found).collect();
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, AccessMode, CreateKind, ModifyKind, RemoveKind};
    use std::{fs, path::Path, time::Instant};

    fn project(path: &Path, name: &str) -> OpenProject {
        OpenProject {
            dependencies: Vec::new(),
            name: name.into(),
            root: path.into(),
            generated: vec!["generated".into()],
        }
    }

    fn write(root: &Path, name: &str) {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "source").unwrap();
    }

    fn finder(limits: Limits, watch: bool) -> Finder {
        Finder::start(limits, Arc::new(|| {}), watch).unwrap()
    }

    fn wait(finder: &Finder, condition: impl Fn(&Results) -> bool) -> Arc<Results> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let results = finder.poll();
            if !results.busy && condition(&results) {
                return results;
            }
            assert!(Instant::now() < deadline, "last results: {results:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_changed_file_list_never_outdates_a_newer_request() {
        let revision = AtomicU64::new(5);
        assert_eq!(outdate(&revision, 5), 6);
        assert_eq!(revision.load(Ordering::Acquire), 6);
        // A query arrived while the files were being read.
        revision.fetch_add(1, Ordering::AcqRel);
        assert_eq!(outdate(&revision, 6), 6);
        assert_eq!(revision.load(Ordering::Acquire), 7);
    }

    /// A finder without a watcher that counts how often it announces results.
    fn counting_finder(limits: Limits) -> (Finder, Arc<AtomicU64>) {
        let published = Arc::new(AtomicU64::new(0));
        let count = published.clone();
        let finder = Finder::start(
            limits,
            Arc::new(move || {
                count.fetch_add(1, Ordering::AcqRel);
            }),
            false,
        )
        .unwrap();
        (finder, published)
    }

    /// Waits until `condition` holds, polling the state the worker leaves behind.
    fn until(what: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Reports `paths` as a watcher would and wakes the worker.
    fn report(finder: &Finder, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            record(&finder.shared, Ok(modified(path)));
        }
        let _ = finder.wake.try_send(());
    }

    fn modified(path: PathBuf) -> Event {
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path(path)
    }

    /// Ends `finder` and waits for its worker, after which every callback has run.
    fn finish(finder: Finder) {
        let worker = Arc::downgrade(&finder.shared);
        drop(finder);
        until("the worker ends", || worker.upgrade().is_none());
    }

    #[test]
    fn wake_ups_that_change_nothing_publish_nothing() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "file.rs");
        let (finder, published) = counting_finder(Limits::default());
        finder.set_projects(vec![project(root.path(), "alpha")], false);
        until("the first result is announced", || {
            published.load(Ordering::Acquire) == 1
        });
        // A change inside the project that leaves the files as they are.
        report(
            &finder,
            [root.path().canonicalize().unwrap().join("ghost.rs")],
        );
        until("the change is read", || {
            lock(&finder.shared.changes).paths.is_empty()
        });
        finder.refresh();
        wait(&finder, |r| r.total == 1);
        finish(finder);
        assert_eq!(
            published.load(Ordering::Acquire),
            2,
            "first read and refresh"
        );
    }

    #[test]
    fn reaching_a_bound_during_an_update_is_published_without_a_new_query() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "a.rs");
        write(root.path(), "b.rs");
        let limits = Limits {
            entries: 100,
            path_bytes: "a.rs".len() + "b.rs".len(),
        };
        let (finder, _) = counting_finder(limits);
        finder.set_projects(vec![project(root.path(), "alpha")], false);
        let complete = wait(&finder, |r| r.total == 2);
        assert!(!complete.truncated);
        write(root.path(), "c.rs");
        report(&finder, [root.path().canonicalize().unwrap().join("c.rs")]);
        let limited = wait(&finder, |r| r.truncated);
        assert_eq!(limited.files, complete.files);
        assert_eq!(limited.total, 2);
    }

    #[test]
    fn events_that_concern_no_project_are_dropped_before_they_are_counted() {
        let parent = tempfile::tempdir().unwrap();
        let parent_path = parent.path().canonicalize().unwrap();
        write(&parent_path, "crate/private.rs");
        write(&parent_path, "crate/public.rs");
        fs::write(parent_path.join(".gitignore"), "private.rs\n").unwrap();
        let (finder, _) = counting_finder(Limits::default());
        finder.set_projects(vec![project(&parent_path.join("crate"), "crate")], false);
        let hidden = wait(&finder, |r| r.total == 1);
        assert!(hidden.errors.is_empty());

        // More unrelated entries than a notification queue holds.
        let burst = (0..MAX_CHANGED_PATHS + 10).map(|n| parent_path.join(format!("other{n}")));
        for path in burst {
            record(&finder.shared, Ok(modified(path)));
        }
        {
            let changes = lock(&finder.shared.changes);
            assert!(!changes.lost && changes.paths.is_empty());
        }
        // The parent's rule file still gets through.
        fs::write(parent_path.join(".gitignore"), "").unwrap();
        report(&finder, [parent_path.join(".gitignore")]);
        let shown = wait(&finder, |r| r.total == 2);
        assert!(shown.errors.is_empty(), "{:?}", shown.errors);
    }

    #[test]
    fn opening_and_reading_files_is_not_a_change() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().canonicalize().unwrap();
        let (finder, _) = counting_finder(Limits::default());
        finder.set_projects(vec![project(&inside, "alpha")], false);
        wait(&finder, |_| true);
        let event = |kind| Event::new(kind).add_path(inside.join("src/a.rs"));
        for kind in [
            EventKind::Access(AccessKind::Open(AccessMode::Any)),
            EventKind::Access(AccessKind::Close(AccessMode::Read)),
            EventKind::Access(AccessKind::Any),
        ] {
            record(&finder.shared, Ok(event(kind)));
        }
        assert!(lock(&finder.shared.changes).paths.is_empty());
        for kind in [
            EventKind::Create(CreateKind::File),
            EventKind::Modify(ModifyKind::Any),
            EventKind::Remove(RemoveKind::File),
        ] {
            record(&finder.shared, Ok(event(kind)));
        }
        assert_eq!(lock(&finder.shared.changes).paths.len(), 1, "one path");
        // A report that events were dropped is a loss; a repeated path is not.
        let overflow = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(!lock(&finder.shared.changes).lost);
        record(&finder.shared, Ok(overflow));
        assert!(lock(&finder.shared.changes).lost);
    }

    #[test]
    fn a_repeated_path_does_not_overflow_the_queue() {
        let mut changes = Changes::default();
        for n in 0..MAX_CHANGED_PATHS {
            changes.add(PathBuf::from(format!("/p/{n}")));
        }
        changes.add(PathBuf::from("/p/0"));
        assert!(!changes.lost);
        changes.add(PathBuf::from("/p/new"));
        assert!(changes.lost);
    }

    #[test]
    fn a_quiet_project_with_rule_files_does_no_work_however_its_files_are_read() {
        let parent = tempfile::tempdir().unwrap();
        let parent_path = parent.path().canonicalize().unwrap();
        write(&parent_path, "crate/src/a.rs");
        write(&parent_path, "crate/private.rs");
        fs::write(parent_path.join(".gitignore"), "private.rs\n").unwrap();
        fs::write(parent_path.join("crate/.gitignore"), "none.rs\n").unwrap();
        let finder = Finder::start(Limits::default(), Arc::new(|| {}), true).unwrap();
        finder.set_projects(vec![project(&parent_path.join("crate"), "crate")], false);
        wait(&finder, |r| r.total == 2);
        // Everything the finder itself reads, read again from outside.
        for _ in 0..3 {
            let _ = fs::read_to_string(parent_path.join("crate/src/a.rs")).unwrap();
            let _ = fs::read_dir(parent_path.join("crate/src")).unwrap().count();
            let _ = fs::read_to_string(parent_path.join(".gitignore")).unwrap();
            let _ = fs::read_to_string(parent_path.join("crate/.gitignore")).unwrap();
        }
        // Several quiet periods, long enough for any change to have been applied.
        for _ in 0..(DEBOUNCE * 5).as_millis() / 20 {
            thread::sleep(Duration::from_millis(20));
            assert!(lock(&finder.shared.changes).paths.is_empty());
        }
        assert_eq!(finder.shared.reads.load(Ordering::Acquire), 0);

        // Real changes are still followed, including a parent's rule file.
        fs::write(parent_path.join(".gitignore"), "").unwrap();
        wait(&finder, |r| r.total == 3);
        assert!(finder.shared.reads.load(Ordering::Acquire) > 0);
    }

    #[test]
    fn an_interrupted_update_is_applied_later_without_a_loss_notice() {
        let mut changes = Changes::default();
        changes.add(PathBuf::from("/p/a"));
        let mut unapplied = std::mem::take(&mut changes);
        unapplied.rescan = true;
        let mut queue = Changes::default();
        queue.restore(unapplied);
        assert!(queue.rescan && !queue.lost && queue.paths.len() == 1);
        assert!(queue.due_in().is_some());

        let root = tempfile::tempdir().unwrap();
        write(root.path(), "a.rs");
        let other = tempfile::tempdir().unwrap();
        write(other.path(), "b.rs");
        let (finder, _) = counting_finder(Limits::default());
        finder.set_projects(vec![project(root.path(), "alpha")], false);
        wait(&finder, |r| r.total == 1);
        write(root.path(), "late.rs");
        report(
            &finder,
            [root.path().canonicalize().unwrap().join("late.rs")],
        );
        // A newer request may arrive before, during or after the update.
        finder.set_projects(
            vec![project(root.path(), "alpha"), project(other.path(), "beta")],
            false,
        );
        let results = wait(&finder, |r| r.total == 3);
        assert!(results.errors.is_empty(), "{:?}", results.errors);
    }

    #[test]
    fn too_many_changes_in_a_project_mean_some_were_missed() {
        let root = tempfile::tempdir().unwrap();
        let (finder, _) = counting_finder(Limits::default());
        let inside = root.path().canonicalize().unwrap();
        finder.set_projects(vec![project(&inside, "alpha")], false);
        wait(&finder, |_| true);
        let burst = (0..MAX_CHANGED_PATHS + 10).map(|n| inside.join(format!("f{n}")));
        for path in burst {
            record(&finder.shared, Ok(modified(path)));
        }
        assert!(lock(&finder.shared.changes).lost);
    }

    #[test]
    fn setting_the_same_request_again_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "file.rs");
        let finder = finder(Limits::default(), false);
        let projects = vec![project(root.path(), "alpha")];
        finder.set_projects(projects.clone(), false);
        wait(&finder, |r| r.total == 1);
        let revision = finder.shared.revision.load(Ordering::Acquire);
        finder.set_projects(projects, false);
        finder.query("");
        assert_eq!(finder.shared.revision.load(Ordering::Acquire), revision);
        assert!(!finder.poll().busy);
    }

    #[test]
    fn long_queries_are_cut_and_rapid_queries_end_with_the_last() {
        let root = tempfile::tempdir().unwrap();
        for n in 0..500 {
            write(root.path(), &format!("file{n}.rs"));
        }
        let finder = finder(Limits::default(), false);
        finder.set_projects(vec![project(root.path(), "alpha")], false);
        wait(&finder, |r| r.total == 500);
        for query in ["file1", "file33", "nonsense", "file499"] {
            finder.query(query);
        }
        let results = wait(&finder, |r| r.matched == 1);
        assert_eq!(results.files[0].file.relative, Path::new("file499.rs"));
        finder.query(&"x".repeat(5000));
        assert_eq!(
            lock(&finder.shared.request).query.chars().count(),
            MAX_QUERY
        );
        wait(&finder, |r| r.matched == 0);
    }

    #[test]
    fn files_used_before_come_first() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        for name in ["a/lib.rs", "b/lib.rs", "c/lib.rs", "library/x.rs"] {
            write(&root, name);
        }
        let finder = finder(Limits::default(), false);
        finder.set_projects(vec![project(&root, "alpha")], false);
        let paths = |condition: fn(&Results) -> bool| -> Vec<String> {
            let results = wait(&finder, condition);
            let path = |found: &Found| found.file.relative.display().to_string();
            results.files.iter().map(path).collect()
        };
        finder.start_over(vec![root.join("c/lib.rs"), root.join("gone.rs")]);
        assert_eq!(paths(|results| results.recent), ["c/lib.rs"]);
        finder.query("lib.rs");
        let found = paths(|results| !results.recent);
        assert_eq!(found[..3], ["c/lib.rs", "a/lib.rs", "b/lib.rs"]);
        assert_eq!(finder.poll().files[0].letters, [2, 3, 4, 5, 6, 7]);
        finder.start_over(Vec::new());
        assert_eq!(paths(|results| !results.recent).len(), 4);
    }

    #[test]
    fn closing_projects_withdraws_their_candidates() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "file.rs");
        let finder = finder(Limits::default(), false);
        finder.query("file");
        for _ in 0..30 {
            finder.set_projects(vec![project(root.path(), "alpha")], false);
            wait(&finder, |r| r.matched == 1);
            finder.set_projects(vec![], false);
            assert!(finder.poll().files.is_empty());
            wait(&finder, |r| r.total == 0);
        }
    }

    #[test]
    fn bounds_and_missing_projects_are_visible() {
        let root = tempfile::tempdir().unwrap();
        for n in 0..20 {
            write(root.path(), &format!("file{n}.rs"));
        }
        for limits in [
            Limits {
                entries: 4,
                path_bytes: 10_000,
            },
            Limits {
                entries: 100,
                path_bytes: 1,
            },
        ] {
            let finder = finder(limits, false);
            finder.set_projects(vec![project(root.path(), "alpha")], false);
            assert!(wait(&finder, |_| true).truncated);
        }
        let finder = finder(Limits::default(), false);
        finder.set_projects(vec![project(&root.path().join("missing"), "gone")], false);
        let results = wait(&finder, |_| true);
        assert!(results.errors[0].contains("Project unavailable"));
    }

    #[test]
    fn dropping_the_finder_releases_the_worker_and_its_watches() {
        let root = tempfile::tempdir().unwrap();
        for n in 0..500 {
            write(root.path(), &format!("sub{}/file{n}.rs", n % 5));
        }
        let finder = finder(Limits::default(), true);
        let worker = Arc::downgrade(&finder.shared);
        finder.set_projects(vec![project(root.path(), "alpha")], false);
        drop(finder);
        let deadline = Instant::now() + Duration::from_secs(10);
        while worker.upgrade().is_some() {
            assert!(Instant::now() < deadline, "worker leaked");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn this_workspace_is_found_without_build_output() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let finder = finder(Limits::default(), false);
        finder.set_projects(
            vec![project(&root.canonicalize().unwrap(), "RetroWork")],
            false,
        );
        finder.query("cr/pl/src/lib");
        let results = wait(&finder, |r| r.matched > 0);
        assert!(
            results
                .files
                .iter()
                .any(|found| found.file.relative == Path::new("crates/platform/src/lib.rs"))
        );
        assert!(!results.truncated);
        assert!(results.errors.is_empty(), "{:?}", results.errors);
    }

    #[test]
    fn lost_notifications_read_everything_again() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), "old.rs");
        let finder = finder(Limits::default(), false);
        finder.set_projects(vec![project(root.path(), "alpha")], false);
        wait(&finder, |r| r.total == 1);
        write(root.path(), "unreported.rs");
        record(&finder.shared, Err(notify::Error::generic("overflow")));
        let _ = finder.wake.try_send(());
        let results = wait(&finder, |r| r.total == 2);
        assert!(results.errors.iter().any(|e| e.contains("were lost")));
    }
}
