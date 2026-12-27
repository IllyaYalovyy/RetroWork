//! Filesystem watches for open source documents.
//!
//! One `notify` watcher serves every document. It watches each file's parent
//! directory so that deletion and atomic replacement (write a temporary file,
//! rename it over the original) are seen. Events only set a flag on the
//! affected document, so memory use and work stay bounded by the number of open
//! documents however many events arrive.
//!
//! Many tools empty a file before they write it. A flagged file is therefore
//! read only after nothing touched it for a moment, or its document would show
//! the empty text in between and lose the place of the caret.
//!
//! A watched directory can be removed or moved, and the notify queue can
//! overflow. The operating system's watch is then gone or misdirected, so the
//! registry marks directories stale and the reading worker watches them again
//! once they exist, then flags their files.
//!
//! Two locks are involved. The watcher lock is held for every whole operation
//! that opens or closes a directory watch, so ownership changes and recovery
//! never interleave. The registry lock is held only briefly and never across a
//! call into the operating system, because the notify thread needs it.

use notify::{
    Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _,
    event::{ModifyKind, RenameMode},
};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// How long nothing may touch a changed file before it is read.
pub(crate) const QUIET: Duration = Duration::from_millis(50);
/// A file that something writes all the time is read this long after its first
/// change at the latest.
const PATIENCE: Duration = Duration::from_secs(1);
/// How long the worker waits before it tries again to watch a recreated directory.
const RECOVERY_PAUSE: Duration = Duration::from_secs(1);

/// Wakes the worker that reads changed files. May be called from any thread.
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

/// The flag of a file that has to be read again.
#[derive(Clone, Copy)]
struct Change {
    since: Instant,
    /// When to read the file, unless something touches it again before.
    due: Instant,
}

/// One watched file and what its reader needs to deliver a result.
struct Entry<T> {
    path: PathBuf,
    directory: PathBuf,
    target: T,
    changed: Option<Change>,
}

impl<T> Entry<T> {
    /// Notes that something touched the file, which may still be writing it.
    fn touch(&mut self, now: Instant) {
        let since = self.changed.map_or(now, |change| change.since);
        let due = (now + QUIET).min(since + PATIENCE);
        self.changed = Some(Change { since, due });
    }

    /// Asks for the file to be read, at once unless something just touched it.
    fn request(&mut self, now: Instant) {
        self.changed.get_or_insert(Change {
            since: now,
            due: now,
        });
    }

    fn is_due(&self, now: Instant) -> bool {
        self.changed.is_some_and(|change| change.due <= now)
    }
}

/// A watched directory and the files that depend on it.
struct Directory {
    owners: usize,
    /// The operating-system watch ended, follows a moved directory, or may have lost events.
    stale: bool,
    /// Counts invalidations, so that a recovery that began before one cannot clear it.
    generation: u64,
}

impl Directory {
    /// Marks the watch stale. Returns whether it was live before.
    fn invalidate(&mut self) -> bool {
        self.generation += 1;
        !std::mem::replace(&mut self.stale, true)
    }
}

/// The watched files and directories, shared with the notify thread.
struct Registry<T> {
    entries: HashMap<u64, Entry<T>>,
    directories: HashMap<PathBuf, Directory>,
    next_id: u64,
}

type Shared<T> = Arc<Mutex<Registry<T>>>;
type SharedWatcher = Arc<Mutex<RecommendedWatcher>>;

/// A panic elsewhere cannot leave the registry or watcher inconsistent, so poisoning is ignored.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts watching `directory`, dropping any earlier watch of that path first.
/// Fails while the directory does not exist.
fn establish(watcher: &mut RecommendedWatcher, directory: &Path) -> io::Result<()> {
    // An error here only means there was no earlier watch.
    let _ = watcher.unwatch(directory);
    watcher
        .watch(directory, RecursiveMode::NonRecursive)
        .map_err(io::Error::other)
}

impl<T> Registry<T> {
    /// Flags the files an event touched. Events that may have been lost (a watcher
    /// error or a queue overflow) flag every file and make every directory stale. A
    /// removed or renamed watched directory becomes stale. Returns whether the
    /// worker has anything to do.
    fn mark(&mut self, event: notify::Result<Event>) -> bool {
        let lost = event.as_ref().map_or(true, Event::need_rescan);
        let mut marked = lost;
        if lost {
            for directory in self.directories.values_mut() {
                directory.invalidate();
            }
        }
        let event = event.ok().filter(|event| !event.kind.is_access());
        if let Some(event) = &event
            && matches!(
                event.kind,
                EventKind::Remove(_)
                    | EventKind::Modify(ModifyKind::Name(RenameMode::From | RenameMode::Any))
            )
        {
            for path in &event.paths {
                if let Some(directory) = self.directories.get_mut(path) {
                    marked |= directory.invalidate();
                }
            }
        }
        let now = Instant::now();
        for entry in self.entries.values_mut() {
            let touched = lost
                || event.as_ref().is_some_and(|event| {
                    event
                        .paths
                        .iter()
                        .any(|path| *path == entry.path || *path == entry.directory)
                });
            if touched {
                entry.touch(now);
            }
            marked |= touched;
        }
        marked
    }

    /// The generation of `directory` if it is stale.
    fn stale_generation(&self, directory: &Path) -> Option<u64> {
        self.directories
            .get(directory)
            .filter(|directory| directory.stale)
            .map(|directory| directory.generation)
    }

    /// Records a successful watch begun at `generation` and flags the directory's
    /// files for rereading. Does nothing if the directory was invalidated again
    /// or closed meanwhile.
    fn recovered(&mut self, directory: &Path, generation: u64) {
        let Some(state) = self.directories.get_mut(directory) else {
            return;
        };
        if state.generation != generation {
            return;
        }
        state.stale = false;
        let now = Instant::now();
        for entry in self.entries.values_mut() {
            if entry.directory == directory {
                entry.request(now);
            }
        }
    }
}

/// Watches the directories of open files. Create and use it on one thread.
pub(crate) struct Watches<T> {
    watcher: SharedWatcher,
    registry: Shared<T>,
    wake: Wake,
}

/// Stops watching one file when dropped.
pub(crate) struct Watch<T> {
    id: u64,
    watches: Weak<Watches<T>>,
}

/// The flagged files, taken by the worker that rereads them. Usable from any thread.
pub(crate) struct Pending<T> {
    registry: Shared<T>,
    watcher: SharedWatcher,
}

impl<T: Send + 'static> Watches<T> {
    /// Starts the notify watcher. `wake` runs whenever a watched file may have changed.
    pub(crate) fn new(wake: Wake) -> io::Result<Rc<Self>> {
        let registry = Arc::new(Mutex::new(Registry {
            entries: HashMap::new(),
            directories: HashMap::new(),
            next_id: 0,
        }));
        let shared = Arc::clone(&registry);
        let notify_wake = Arc::clone(&wake);
        let watcher = notify::recommended_watcher(move |event| {
            if lock(&shared).mark(event) {
                notify_wake();
            }
        })
        .map_err(io::Error::other)?;
        Ok(Rc::new(Self {
            watcher: Arc::new(Mutex::new(watcher)),
            registry,
            wake,
        }))
    }
}

impl<T> Watches<T> {
    /// Watches the absolute file `path`. The file starts out flagged so that a
    /// change made before the watch began is noticed too.
    pub(crate) fn watch(self: &Rc<Self>, path: &Path, target: T) -> io::Result<Watch<T>> {
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("path has no parent directory"))?
            .to_owned();
        let mut watcher = lock(&self.watcher);
        let stale = {
            let mut registry = lock(&self.registry);
            let state = registry
                .directories
                .entry(directory.clone())
                .or_insert(Directory {
                    owners: 0,
                    stale: true,
                    generation: 0,
                });
            state.owners += 1;
            state.stale.then_some(state.generation)
        };
        if let Some(generation) = stale {
            if let Err(error) = establish(&mut watcher, &directory) {
                self.close_owner(&mut watcher, &directory);
                return Err(error);
            }
            lock(&self.registry).recovered(&directory, generation);
        }
        let mut entry = Entry {
            path: path.to_owned(),
            directory,
            target,
            changed: None,
        };
        entry.touch(Instant::now());
        let mut registry = lock(&self.registry);
        let id = registry.next_id;
        registry.next_id += 1;
        registry.entries.insert(id, entry);
        drop(registry);
        (self.wake)();
        Ok(Watch {
            id,
            watches: Rc::downgrade(self),
        })
    }

    /// Hands the worker its view of the flagged files.
    pub(crate) fn pending(&self) -> Pending<T> {
        Pending {
            registry: Arc::clone(&self.registry),
            watcher: Arc::clone(&self.watcher),
        }
    }

    fn flag(&self, id: u64) {
        if let Some(entry) = lock(&self.registry).entries.get_mut(&id) {
            entry.request(Instant::now());
            (self.wake)();
        }
    }

    /// Gives up one owner of `directory` and ends its watch with the last one.
    fn close_owner(&self, watcher: &mut RecommendedWatcher, directory: &Path) {
        let mut registry = lock(&self.registry);
        let state = registry
            .directories
            .get_mut(directory)
            .expect("an owned directory is registered");
        state.owners -= 1;
        if state.owners == 0 {
            registry.directories.remove(directory);
            drop(registry);
            // A directory that is already gone has ended its watch by itself.
            let _ = watcher.unwatch(directory);
        }
    }

    fn release(&self, id: u64) {
        let mut watcher = lock(&self.watcher);
        let Some(entry) = lock(&self.registry).entries.remove(&id) else {
            return;
        };
        self.close_owner(&mut watcher, &entry.directory);
    }

    /// Number of watched directories.
    #[cfg(test)]
    fn directories(&self) -> usize {
        lock(&self.registry).directories.len()
    }
}

impl<T> Watch<T> {
    /// Asks for the file to be read again, for example after an observation proved stale.
    pub(crate) fn recheck(&self) {
        if let Some(watches) = self.watches.upgrade() {
            watches.flag(self.id);
        }
    }
}

impl<T> Drop for Watch<T> {
    fn drop(&mut self) {
        if let Some(watches) = self.watches.upgrade() {
            watches.release(self.id);
        }
    }
}

impl<T: Clone> Pending<T> {
    /// Returns each flagged file that nothing touched for a moment, with its
    /// target, and clears its flag. First tries to watch stale directories
    /// again; the files of one that succeeds are flagged too.
    pub(crate) fn take(&self) -> Vec<(PathBuf, T)> {
        self.take_after_listing(|| {})
    }

    /// As [`Pending::take`], calling `listed` once the stale directories are chosen
    /// and before any of them is watched. Tests use it to interleave other work there.
    fn take_after_listing(&self, listed: impl FnOnce()) -> Vec<(PathBuf, T)> {
        let stale: Vec<PathBuf> = lock(&self.registry)
            .directories
            .iter()
            .filter(|(_, directory)| directory.stale)
            .map(|(path, _)| path.clone())
            .collect();
        listed();
        for directory in stale {
            let mut watcher = lock(&self.watcher);
            // The directory may have closed or recovered since the list was made.
            let Some(generation) = lock(&self.registry).stale_generation(&directory) else {
                continue;
            };
            if establish(&mut watcher, &directory).is_ok() {
                lock(&self.registry).recovered(&directory, generation);
            }
        }
        let now = Instant::now();
        let mut registry = lock(&self.registry);
        let entries = registry.entries.values_mut();
        let due = entries.filter(|entry| entry.is_due(now)).map(|entry| {
            entry.changed = None;
            (entry.path.clone(), entry.target.clone())
        });
        due.collect()
    }
}

impl<T> Pending<T> {
    /// How long the worker should wait at most before it calls [`Pending::take`]
    /// again: until a flagged file can be read, or for a pause while a directory
    /// waits to be watched again.
    pub(crate) fn wait(&self) -> Option<Duration> {
        let retry = self.is_recovering().then_some(RECOVERY_PAUSE);
        let registry = lock(&self.registry);
        let changes = registry.entries.values().filter_map(|entry| entry.changed);
        let now = Instant::now();
        let waits = changes.map(|change| change.due.saturating_duration_since(now));
        waits.chain(retry).min()
    }

    /// Whether a directory still waits to be watched again.
    fn is_recovering(&self) -> bool {
        lock(&self.registry)
            .directories
            .values()
            .any(|directory| directory.stale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind};
    use std::{fs, sync::mpsc, thread::sleep};

    fn watches() -> (Rc<Watches<u8>>, mpsc::Receiver<()>) {
        let (sender, wakes) = mpsc::channel();
        let sender = Mutex::new(sender);
        let wake: Wake = Arc::new(move || {
            let _ = sender.lock().unwrap().send(());
        });
        (Watches::new(wake).unwrap(), wakes)
    }

    /// Waits for the watcher to flag something and returns the flagged files.
    fn flagged(pending: &Pending<u8>, wakes: &mpsc::Receiver<()>) -> Vec<(PathBuf, u8)> {
        wakes
            .recv_timeout(Duration::from_secs(10))
            .expect("the watcher reports the change");
        taken_eventually(pending)
    }

    /// Calls `take` until it returns files, as the worker does.
    fn taken_eventually(pending: &Pending<u8>) -> Vec<(PathBuf, u8)> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let found = pending.take();
            if !found.is_empty() {
                return found;
            }
            assert!(Instant::now() < deadline, "nothing was flagged");
            sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the watcher has gone quiet, then forgets what it flagged.
    fn quiet(pending: &Pending<u8>, wakes: &mpsc::Receiver<()>) {
        while wakes.recv_timeout(Duration::from_millis(200)).is_ok() {}
        pending.take();
    }

    #[test]
    fn a_file_is_read_after_its_writer_has_finished() {
        let start = Instant::now();
        let mut entry = Entry {
            path: "/d/a.rs".into(),
            directory: "/d".into(),
            target: 0u8,
            changed: None,
        };
        entry.touch(start);
        assert!(!entry.is_due(start));
        entry.touch(start + QUIET / 2);
        entry.request(start + QUIET / 2);
        assert!(!entry.is_due(start + QUIET));
        assert!(entry.is_due(start + QUIET * 2));
        // A file that something writes all the time is shown now and then.
        for step in 0..100 {
            entry.touch(start + QUIET / 2 * step);
        }
        assert!(entry.is_due(start + PATIENCE));
    }

    #[test]
    fn modification_deletion_and_atomic_replacement_flag_only_the_watched_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("a.rs");
        let other = path.with_file_name("b.rs");
        fs::write(&path, "one").unwrap();
        let (watches, wakes) = watches();
        let pending = watches.pending();
        let _watch = watches.watch(&path, 7).unwrap();
        let first = taken_eventually(&pending);
        assert_eq!(first.len(), 1, "a new watch starts flagged");
        assert!(pending.take().is_empty(), "taking clears the flag");
        quiet(&pending, &wakes);

        fs::write(&other, "unrelated").unwrap();
        fs::write(&path, "two").unwrap();
        assert_eq!(flagged(&pending, &wakes), [(path.clone(), 7)]);
        quiet(&pending, &wakes);

        let temporary = path.with_file_name("a.tmp");
        fs::write(&temporary, "three").unwrap();
        fs::rename(&temporary, &path).unwrap();
        assert_eq!(flagged(&pending, &wakes), [(path.clone(), 7)]);
        quiet(&pending, &wakes);

        fs::remove_file(&path).unwrap();
        assert_eq!(flagged(&pending, &wakes), [(path, 7)]);
    }

    #[test]
    fn dropping_a_watch_releases_its_directory_after_the_last_file() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let (first, second) = (root.join("a.rs"), root.join("b.rs"));
        let (watches, wakes) = watches();
        let pending = watches.pending();
        let one = watches.watch(&first, 1).unwrap();
        let two = watches.watch(&second, 2).unwrap();
        assert_eq!(watches.directories(), 1);
        quiet(&pending, &wakes);
        drop(one);
        assert_eq!(watches.directories(), 1);
        fs::write(&second, "x").unwrap();
        assert_eq!(flagged(&pending, &wakes), [(second.clone(), 2)]);
        drop(two);
        assert_eq!(watches.directories(), 0);
        assert!(lock(&watches.registry).entries.is_empty());
        quiet(&pending, &wakes);
        fs::write(&second, "y").unwrap();
        assert!(wakes.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(pending.take().is_empty());
    }

    #[test]
    fn recheck_flags_a_live_watch_and_is_harmless_after_the_watches_are_gone() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("a.rs");
        let (watches, wakes) = watches();
        let pending = watches.pending();
        let watch = watches.watch(&path, 1).unwrap();
        quiet(&pending, &wakes);
        watch.recheck();
        assert_eq!(flagged(&pending, &wakes), [(path, 1)]);
        drop(watches);
        watch.recheck();
        drop(watch);
    }

    #[test]
    fn unwatchable_paths_are_errors() {
        let (watches, _wakes) = watches();
        assert!(watches.watch(Path::new("/"), 1).is_err());
        assert!(
            watches
                .watch(Path::new("/nonexistent-retrowork/a.rs"), 1)
                .is_err()
        );
        assert_eq!(watches.directories(), 0);
    }

    #[test]
    fn reads_of_a_file_are_not_changes_and_lost_events_flag_everything() {
        let mut registry = Registry {
            entries: HashMap::new(),
            directories: HashMap::new(),
            next_id: 0,
        };
        registry.entries.insert(
            0,
            Entry {
                path: "/d/a.rs".into(),
                directory: "/d".into(),
                target: 0u8,
                changed: None,
            },
        );
        let access = Event::new(EventKind::Access(AccessKind::Any)).add_path("/d/a.rs".into());
        assert!(!registry.mark(Ok(access)));
        let elsewhere = Event::new(EventKind::Create(CreateKind::File)).add_path("/d/b.rs".into());
        assert!(!registry.mark(Ok(elsewhere)));
        let directory =
            Event::new(EventKind::Remove(notify::event::RemoveKind::Folder)).add_path("/d".into());
        assert!(registry.mark(Ok(directory)));
        registry.entries.get_mut(&0).unwrap().changed = None;
        assert!(registry.mark(Err(notify::Error::generic("events were lost"))));
        assert!(registry.entries[&0].changed.is_some());
    }

    fn overflow() -> Event {
        let event = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(event.need_rescan() && event.paths.is_empty());
        event
    }

    #[test]
    fn a_queue_overflow_delivers_every_file_once() {
        let directories: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
        let (watches, wakes) = watches();
        let pending = watches.pending();
        let _watched: Vec<_> = directories
            .iter()
            .zip(1u8..)
            .map(|(directory, target)| {
                let path = directory.path().canonicalize().unwrap().join("a.rs");
                watches.watch(&path, target).unwrap()
            })
            .collect();
        quiet(&pending, &wakes);
        assert!(lock(&watches.registry).mark(Ok(overflow())));
        sleep(QUIET);
        let targets: Vec<_> = {
            let mut found = pending.take();
            found.sort_by_key(|(_, target)| *target);
            found.into_iter().map(|(_, target)| target).collect()
        };
        assert_eq!(targets, [1, 2, 3]);
        assert!(pending.take().is_empty());
    }

    #[test]
    fn an_invalidation_during_recovery_keeps_the_directory_stale() {
        let mut registry = Registry::<u8> {
            entries: HashMap::new(),
            directories: HashMap::new(),
            next_id: 0,
        };
        let directory = PathBuf::from("/d");
        registry.directories.insert(
            directory.clone(),
            Directory {
                owners: 1,
                stale: true,
                generation: 0,
            },
        );
        let removal = || {
            Ok(
                Event::new(EventKind::Remove(notify::event::RemoveKind::Folder))
                    .add_path("/d".into()),
            )
        };
        assert_eq!(registry.stale_generation(&directory), Some(0));
        // The directory is removed again while a recovery that began at generation 0 runs.
        registry.mark(removal());
        registry.recovered(&directory, 0);
        assert_eq!(registry.stale_generation(&directory), Some(1));
        registry.recovered(&directory, 1);
        assert_eq!(registry.stale_generation(&directory), None);
        // A watch that closed meanwhile is not resurrected.
        registry.directories.remove(&directory);
        registry.recovered(&directory, 1);
        assert!(registry.directories.is_empty());
    }

    #[test]
    fn a_removed_and_recreated_directory_is_watched_again() {
        let parent = tempfile::tempdir().unwrap();
        let directory = parent.path().canonicalize().unwrap().join("src");
        fs::create_dir(&directory).unwrap();
        let (first, second) = (directory.join("a.rs"), directory.join("b.rs"));
        fs::write(&first, "one").unwrap();
        let (watches, wakes) = watches();
        let pending = watches.pending();
        let one = watches.watch(&first, 1).unwrap();
        quiet(&pending, &wakes);

        fs::remove_dir_all(&directory).unwrap();
        while !pending.is_recovering() {
            wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        fs::create_dir(&directory).unwrap();
        fs::write(&first, "restored").unwrap();
        assert_eq!(taken_eventually(&pending), [(first.clone(), 1)]);
        assert!(!pending.is_recovering());
        quiet(&pending, &wakes);

        fs::write(&first, "edited again").unwrap();
        assert_eq!(flagged(&pending, &wakes), [(first.clone(), 1)]);
        quiet(&pending, &wakes);

        // A second file in the recreated directory shares the renewed watch.
        let two = watches.watch(&second, 2).unwrap();
        assert_eq!(watches.directories(), 1);
        quiet(&pending, &wakes);
        fs::write(&second, "new").unwrap();
        assert_eq!(flagged(&pending, &wakes), [(second, 2)]);
        drop(one);
        drop(two);
        assert_eq!(watches.directories(), 0);
    }

    #[test]
    fn opening_a_file_in_a_removed_directory_renews_its_watch() {
        let parent = tempfile::tempdir().unwrap();
        let directory = parent.path().canonicalize().unwrap().join("src");
        fs::create_dir(&directory).unwrap();
        let (first, second) = (directory.join("a.rs"), directory.join("b.rs"));
        let (watches, wakes) = watches();
        let pending = watches.pending();
        let _one = watches.watch(&first, 1).unwrap();
        quiet(&pending, &wakes);
        fs::remove_dir(&directory).unwrap();
        while !pending.is_recovering() {
            wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        fs::create_dir(&directory).unwrap();
        let _two = watches.watch(&second, 2).unwrap();
        assert!(!pending.is_recovering());
        sleep(QUIET);
        let mut files = pending.take();
        files.sort_by_key(|(_, target)| *target);
        assert_eq!(files, [(first, 1), (second, 2)]);
    }

    #[test]
    fn a_missed_directory_removal_is_repaired_by_the_overflow_signal() {
        let parent = tempfile::tempdir().unwrap();
        let directory = parent.path().canonicalize().unwrap().join("src");
        fs::create_dir(&directory).unwrap();
        let file = directory.join("a.rs");
        let (watches, wakes) = watches();
        let pending = watches.pending();
        let _watch = watches.watch(&file, 1).unwrap();
        quiet(&pending, &wakes);

        fs::remove_dir(&directory).unwrap();
        while !pending.is_recovering() {
            wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        // Pretend the removal event was lost: the registry believes the watch is live.
        lock(&watches.registry)
            .directories
            .values_mut()
            .for_each(|state| state.stale = false);
        quiet(&pending, &wakes);
        assert!(!pending.is_recovering());

        assert!(lock(&watches.registry).mark(Ok(overflow())));
        assert!(pending.is_recovering());
        fs::create_dir(&directory).unwrap();
        fs::write(&file, "back").unwrap();
        assert_eq!(taken_eventually(&pending), [(file.clone(), 1)]);
        assert!(!pending.is_recovering());
        quiet(&pending, &wakes);
        fs::write(&file, "edited after recovery").unwrap();
        assert_eq!(flagged(&pending, &wakes), [(file, 1)]);
    }

    /// Counts the inotify watches of this process that watch `directory`'s inode.
    fn inotify_watches_on(directory: &Path) -> usize {
        use std::os::unix::fs::MetadataExt as _;
        let inode = fs::metadata(directory).unwrap().ino();
        let mut count = 0;
        for fd in fs::read_dir("/proc/self/fd").unwrap().flatten() {
            if fs::read_link(fd.path()).is_ok_and(|target| target.ends_with("anon_inode:inotify"))
                && let Ok(info) = fs::read_to_string(format!(
                    "/proc/self/fdinfo/{}",
                    fd.file_name().to_string_lossy()
                ))
            {
                count += info
                    .lines()
                    .filter_map(|line| line.strip_prefix("inotify wd:"))
                    .filter_map(|line| line.split("ino:").nth(1)?.split_whitespace().next())
                    .filter(|ino| u64::from_str_radix(ino, 16) == Ok(inode))
                    .count();
            }
        }
        count
    }

    #[test]
    fn closing_the_last_document_during_recovery_registers_nothing() {
        let parent = tempfile::tempdir().unwrap();
        let directory = parent.path().canonicalize().unwrap().join("src");
        fs::create_dir(&directory).unwrap();
        let file = directory.join("a.rs");
        let (watches, wakes) = watches();
        let pending = watches.pending();
        let watch = watches.watch(&file, 1).unwrap();
        assert_eq!(inotify_watches_on(&directory), 1, "the probe sees a watch");
        quiet(&pending, &wakes);
        fs::remove_dir(&directory).unwrap();
        while !pending.is_recovering() {
            wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        fs::create_dir(&directory).unwrap();
        assert_eq!(inotify_watches_on(&directory), 0);

        // Recovery has chosen the stale directory but not yet watched it.
        let (listed, chosen) = mpsc::channel();
        let (resume, resumed) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let pending = &pending;
            let recovery = scope.spawn(move || {
                pending.take_after_listing(|| {
                    listed.send(()).unwrap();
                    resumed.recv().unwrap();
                })
            });
            chosen.recv_timeout(Duration::from_secs(10)).unwrap();
            drop(watch);
            resume.send(()).unwrap();
            assert!(recovery.join().unwrap().is_empty());
        });
        assert_eq!(watches.directories(), 0);
        assert!(!pending.is_recovering());
        assert_eq!(inotify_watches_on(&directory), 0);
    }
}
