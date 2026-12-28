//! Tells a window when files change that it shows or has read.
//!
//! Each file is watched through its folder, so that deleting it and replacing it
//! by another (write a temporary file, rename it over the first) are seen. Events
//! only set a flag for the file they touch, so memory and work stay bounded by the
//! number of files however many events come.
//!
//! Many tools empty a file before they write it. A change is therefore told only
//! after nothing touched the file for a moment, or its reader would see the empty
//! text in between.
//!
//! A watched folder can be removed or moved, and the system can lose events. Its
//! watch is then gone or misdirected, so it is made again once the folder exists,
//! and the files in it count as changed.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::{after, bounded, never, select};
use notify::{
    ErrorKind, Event, EventKind, RecursiveMode,
    event::{ModifyKind, RenameMode},
};
use retrowork_host::{
    files::Watcher,
    place::Place,
    work::{Link, Lost, Work},
};
use serde::{Deserialize, Serialize};

/// How long nothing may touch a changed file before the change is told.
pub const QUIET: Duration = Duration::from_millis(50);
/// A change of a file that something writes all the time is told this long after
/// its first one at the latest.
pub(crate) const PATIENCE: Duration = Duration::from_secs(1);
/// How long to wait before trying again to watch a folder.
pub(crate) const RECOVERY_PAUSE: Duration = Duration::from_secs(1);
/// Events that may wait. When there are more, all files count as changed.
const MAX_EVENTS: usize = 1024;

/// Tells when files change, are removed or replaced.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct WatchFiles;

/// What [`WatchFiles`] is asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Follow {
    /// Watches a file, which need not exist, and neither its folder. It is told once at
    /// the start, because it may have changed since it was read.
    Start(PathBuf),
    /// Ends one start. The file is watched until each of them has ended.
    Stop(PathBuf),
}

/// What [`WatchFiles`] tells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Followed {
    /// These files may have changed. They need to be read to know.
    Changed(BTreeSet<PathBuf>),
    /// Changes of this file are not noticed for now, for this reason.
    Unwatched(PathBuf, String),
}

impl Work for WatchFiles {
    const NAME: &'static str = "watch files";
    type Request = Follow;
    type Event = Followed;
    /// Why the work ended before its time.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Follow, Followed>) -> Self::Answer {
        let (send, events) = bounded(MAX_EVENTS);
        let has_lost = Arc::new(AtomicBool::new(false));
        let loses = Arc::clone(&has_lost);
        let handler = move |event| {
            if send.try_send(event).is_err() {
                loses.store(true, Ordering::Release);
            }
        };
        let mut watches = Watches::new(|| place.files().watcher(Box::new(handler.clone())));
        loop {
            let now = Instant::now();
            if has_lost.swap(false, Ordering::AcqRel) {
                watches.lose_events(now);
            }
            watches.recover(now);
            let changed = watches.take_due(now);
            if !changed.is_empty() {
                link.tell(Followed::Changed(changed));
            }
            let pause = watches.pause(now).map_or_else(never, after);
            select! {
                recv(link.requests()) -> request => match request {
                    Ok(Follow::Start(path)) => {
                        if let Err(error) = watches.start(&path, Instant::now()) {
                            link.tell(Followed::Unwatched(path, error));
                        }
                    }
                    Ok(Follow::Stop(path)) => watches.stop(&path),
                    Err(_) => return Ok(()),
                },
                recv(events) -> event => {
                    let event = event.expect("the watcher has the other end");
                    watches.mark(event, Instant::now());
                }
                recv(pause) -> _ => {}
            }
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// A change of a file that was not told yet.
#[derive(Clone, Copy)]
struct Change {
    since: Instant,
    /// When to tell it, unless something touches the file again before.
    due: Instant,
}

/// The watched files, and their folders.
struct Watches<New> {
    new_watcher: New,
    /// Kept only while there are folders to watch, because each user has few of them.
    watcher: Option<Box<dyn Watcher>>,
    files: BTreeMap<PathBuf, Watched>,
    folders: BTreeMap<PathBuf, Folder>,
}

/// A file that is watched.
#[derive(Default)]
struct Watched {
    /// How many starts have not ended.
    starts: usize,
    change: Option<Change>,
}

/// Whether the system watches a folder.
enum Folder {
    Watched,
    /// The folder is or was gone, or events of it are missing. Holds when to try next.
    Lost(Instant),
}

impl<New: Fn() -> notify::Result<Box<dyn Watcher>>> Watches<New> {
    fn new(new_watcher: New) -> Self {
        Self {
            new_watcher,
            watcher: None,
            files: BTreeMap::new(),
            folders: BTreeMap::new(),
        }
    }

    fn start(&mut self, path: &Path, now: Instant) -> Result<(), String> {
        let folder = path.parent().ok_or("it has no folder")?;
        let file = self.files.entry(path.to_owned()).or_default();
        file.starts += 1;
        touch(&mut file.change, now);
        if let Some(Folder::Watched) = self.folders.get(folder) {
            return Ok(());
        }
        match self.watch(folder, now) {
            // Nothing in there can change before the folder exists.
            Err(error) if !matches!(error.kind, ErrorKind::PathNotFound) => Err(error.to_string()),
            _ => Ok(()),
        }
    }

    fn stop(&mut self, path: &Path) {
        let Some(file) = self.files.get_mut(path) else {
            return;
        };
        file.starts -= 1;
        if file.starts > 0 {
            return;
        }
        self.files.remove(path);
        if let Some(folder) = path.parent()
            && !self.files.keys().any(|file| file.parent() == Some(folder))
            && self.folders.remove(folder).is_some()
        {
            if self.folders.is_empty() {
                self.watcher = None;
            } else if let Some(watcher) = &mut self.watcher {
                // A folder that is gone has ended its watch by itself.
                let _ = watcher.unwatch(folder);
            }
        }
    }

    /// Has the system watch a folder in place of an earlier watch of its path. When
    /// that fails it is tried again later.
    fn watch(&mut self, folder: &Path, now: Instant) -> notify::Result<()> {
        let watched = self.watch_once(folder);
        let state = match watched {
            Ok(()) => Folder::Watched,
            Err(_) => Folder::Lost(now + RECOVERY_PAUSE),
        };
        self.folders.insert(folder.to_owned(), state);
        watched
    }

    fn watch_once(&mut self, folder: &Path) -> notify::Result<()> {
        let watcher = match &mut self.watcher {
            Some(watcher) => watcher,
            none => none.insert((self.new_watcher)()?),
        };
        let _ = watcher.unwatch(folder);
        watcher.watch(folder, RecursiveMode::NonRecursive)
    }

    /// Flags the files that an event touched.
    fn mark(&mut self, event: notify::Result<Event>, now: Instant) {
        let Some(event) = event.ok().filter(|event| !event.need_rescan()) else {
            return self.lose_events(now);
        };
        if event.kind.is_access() {
            return;
        }
        let is_gone = matches!(
            event.kind,
            EventKind::Remove(_)
                | EventKind::Modify(ModifyKind::Name(RenameMode::From | RenameMode::Any))
        );
        for path in &event.paths {
            if is_gone && let Some(folder) = self.folders.get_mut(path) {
                *folder = Folder::Lost(now);
            }
            for (file, watched) in &mut self.files {
                if path == file || Some(path.as_path()) == file.parent() {
                    touch(&mut watched.change, now);
                }
            }
        }
    }

    /// Any file may have changed, and any watch may be gone.
    fn lose_events(&mut self, now: Instant) {
        for folder in self.folders.values_mut() {
            *folder = Folder::Lost(now);
        }
        for file in self.files.values_mut() {
            touch(&mut file.change, now);
        }
    }

    /// Watches lost folders again that exist by now.
    fn recover(&mut self, now: Instant) {
        let lost: Vec<_> = (self.folders.iter())
            .filter(|(_, folder)| matches!(folder, Folder::Lost(next) if *next <= now))
            .map(|(path, _)| path.clone())
            .collect();
        for path in lost {
            if self.watch(&path, now).is_ok() {
                for (file, watched) in &mut self.files {
                    if file.parent() == Some(&path) {
                        touch(&mut watched.change, now);
                    }
                }
            }
        }
    }

    /// Takes the changes that nothing touched for a moment.
    fn take_due(&mut self, now: Instant) -> BTreeSet<PathBuf> {
        let is_due = |change: &mut Change| change.due <= now;
        (self.files.iter_mut())
            .filter_map(|(path, file)| file.change.take_if(is_due).map(|_| path.clone()))
            .collect()
    }

    /// How long nothing is to be done, unless an event or a request comes.
    fn pause(&self, now: Instant) -> Option<Duration> {
        let changes = (self.files.values()).filter_map(|file| Some(file.change?.due));
        let folders = (self.folders.values()).filter_map(|folder| match folder {
            Folder::Watched => None,
            Folder::Lost(next) => Some(*next),
        });
        let next = changes.chain(folders).min()?;
        Some(next.saturating_duration_since(now))
    }
}

/// Notes that something touched a file, which may still be writing it.
fn touch(change: &mut Option<Change>, now: Instant) {
    let since = change.map_or(now, |change| change.since);
    let due = (now + QUIET).min(since + PATIENCE);
    *change = Some(Change { since, due });
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, fs};

    use crossbeam_channel::{Receiver, unbounded};
    use notify::event::{AccessKind, CreateKind, Flag, RemoveKind};
    use retrowork_host::work::{Handle, Told, Works};

    use super::*;

    const LIMIT: Duration = Duration::from_secs(10);

    /// A running work and what it tells.
    struct Watching {
        work: Handle<Follow>,
        told: Receiver<Told<Followed, Result<(), String>>>,
    }

    impl Watching {
        fn new() -> Self {
            let mut works = Works::default();
            works.add::<WatchFiles>();
            let (send, told) = unbounded();
            let sink = Arc::new(move |event| send.send(event).is_ok());
            let work = (Place::this_computer(works).start(WatchFiles, sink)).unwrap();
            Self { work, told }
        }

        /// Watches a file, and takes the news that every new one starts with.
        fn start(&self, path: &Path) {
            assert!(self.work.send(Follow::Start(path.to_owned())));
            assert_eq!(self.next(), [path]);
        }

        fn event(&self) -> Followed {
            match self.told.recv_timeout(LIMIT).expect("something is told") {
                Told::Event(event) => event,
                Told::Ended(answer) => panic!("it ended: {answer:?}"),
            }
        }

        /// The files that changed. The same change can be told more than once.
        fn next(&self) -> Vec<PathBuf> {
            let Followed::Changed(files) = self.event() else {
                panic!("a file cannot be watched");
            };
            files.into_iter().collect()
        }

        /// Waits until no more news comes of what was done so far.
        fn calm(&self) {
            while self.told.recv_timeout(6 * QUIET).is_ok() {}
        }
    }

    /// Files in a new folder, none of which exists.
    fn folder() -> (tempfile::TempDir, PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().canonicalize().unwrap();
        (folder, path)
    }

    #[test]
    fn a_change_is_told_after_its_writer_has_finished() {
        let start = Instant::now();
        let mut change = None;
        touch(&mut change, start);
        touch(&mut change, start + QUIET / 2);
        assert_eq!(change.unwrap().due, start + QUIET / 2 + QUIET);
        // One that something writes all the time is told now and then.
        for step in 0..100 {
            touch(&mut change, start + QUIET / 2 * step);
        }
        assert_eq!(change.unwrap().due, start + PATIENCE);
    }

    #[test]
    fn writing_replacing_and_removing_are_told_of_the_watched_file_only() {
        let (_folder, root) = folder();
        let (path, other) = (root.join("a.rs"), root.join("b.rs"));
        let watching = Watching::new();
        watching.start(&path);
        fs::write(&other, "unrelated").unwrap();
        fs::write(&path, "one").unwrap();
        assert_eq!(watching.next(), [path.as_path()]);
        watching.calm();

        fs::write(root.join("a.tmp"), "two").unwrap();
        fs::rename(root.join("a.tmp"), &path).unwrap();
        assert_eq!(watching.next(), [path.as_path()]);
        watching.calm();

        fs::remove_file(&path).unwrap();
        assert_eq!(watching.next(), [path.as_path()]);
        watching.calm();

        // The folder stays watched for the files that are left.
        watching.start(&other);
        watching.work.send(Follow::Stop(path.clone()));
        fs::write(&path, "nobody watches").unwrap();
        fs::write(&other, "two").unwrap();
        assert_eq!(watching.next(), [other]);
    }

    #[test]
    fn a_file_is_watched_as_soon_as_it_has_a_folder() {
        let (_folder, root) = folder();
        let watching = Watching::new();
        watching.work.send(Follow::Start("/".into()));
        let Followed::Unwatched(which, reason) = watching.event() else {
            panic!("the root is in no folder");
        };
        assert_eq!(
            (which.as_path(), reason.is_empty()),
            (Path::new("/"), false)
        );

        let path = root.join("later/a.rs");
        watching.start(&path);
        fs::create_dir(root.join("later")).unwrap();
        assert_eq!(watching.next(), [path.as_path()]);
        watching.calm();
        fs::write(&path, "new").unwrap();
        assert_eq!(watching.next(), [path]);
    }

    #[test]
    fn a_folder_that_is_made_again_is_watched_again() {
        let (_folder, root) = folder();
        let folder = root.join("src");
        fs::create_dir(&folder).unwrap();
        let (first, second) = (folder.join("a.rs"), folder.join("b.rs"));
        let watching = Watching::new();
        watching.start(&first);
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(watching.next(), [first.as_path()], "it may be gone");
        fs::create_dir(&folder).unwrap();
        fs::write(&first, "restored").unwrap();
        assert_eq!(watching.next(), [first.as_path()]);
        watching.calm();
        fs::write(&first, "edited again").unwrap();
        assert_eq!(watching.next(), [first.as_path()]);
        watching.calm();

        // Another file does not wait until the folder is looked for again.
        fs::remove_dir_all(&folder).unwrap();
        watching.next();
        fs::create_dir(&folder).unwrap();
        watching.work.send(Follow::Start(second.clone()));
        let told: BTreeSet<_> = std::iter::repeat_with(|| watching.next())
            .take_while(|told| *told != [second.clone()])
            .flatten()
            .collect();
        assert!(told.is_subset(&[first].into()));
        fs::write(&second, "new").unwrap();
        watching.next();
    }

    /// Follows nothing.
    struct Nothing;

    impl Watcher for Nothing {
        fn watch(&mut self, path: &Path, _: RecursiveMode) -> notify::Result<()> {
            if path == Path::new("/gone") {
                return Err(notify::Error::path_not_found());
            }
            Ok(())
        }

        fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn events_flag_what_they_touch_and_lost_ones_flag_everything() {
        let now = Instant::now();
        let later = now + QUIET;
        let mut watches = Watches::new(|| Ok(Box::new(Nothing)));
        for path in ["/d/a.rs", "/d/b.rs", "/e/c.rs"] {
            watches.start(Path::new(path), now).unwrap();
        }
        assert_eq!(watches.take_due(now).len(), 0);
        assert_eq!(watches.take_due(later).len(), 3, "new ones are flagged");
        assert_eq!(watches.pause(later), None);

        let event = |kind, path: &str| Ok(Event::new(kind).add_path(path.into()));
        let mut told = |event| {
            watches.mark(event, now);
            watches.recover(now);
            let told = watches.take_due(later);
            assert_eq!(watches.pause(later), None);
            told.len()
        };
        assert_eq!(
            told(event(EventKind::Access(AccessKind::Any), "/d/a.rs")),
            0
        );
        assert_eq!(told(event(EventKind::Create(CreateKind::File), "/d/x")), 0);
        assert_eq!(
            told(event(EventKind::Create(CreateKind::File), "/d/a.rs")),
            1
        );
        assert_eq!(told(event(EventKind::Remove(RemoveKind::Folder), "/d")), 2);
        assert_eq!(told(Err(notify::Error::generic("lost"))), 3);
        assert_eq!(
            told(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan))),
            3
        );
    }

    #[test]
    fn a_missing_folder_is_looked_for_again_after_a_pause() {
        let now = Instant::now();
        let mut watches = Watches::new(|| Ok(Box::new(Nothing)));
        let path = Path::new("/gone/a.rs");
        assert_eq!(watches.start(path, now), Ok(()));
        assert_eq!(watches.take_due(now + QUIET).len(), 1);
        assert_eq!(watches.pause(now), Some(RECOVERY_PAUSE));
        let next = now + RECOVERY_PAUSE;
        watches.recover(next);
        assert_eq!(watches.pause(next), Some(RECOVERY_PAUSE));
        watches.stop(path);
        assert!(watches.folders.is_empty() && watches.pause(now).is_none());
    }

    #[test]
    fn a_watcher_is_asked_for_again_when_the_system_has_none_left() {
        let now = Instant::now();
        let has_one = Cell::new(false);
        let mut watches = Watches::new(|| match has_one.get() {
            true => Ok(Box::new(Nothing)),
            false => Err(notify::Error::generic("too many")),
        });
        let path = Path::new("/d/a.rs");
        assert_eq!(watches.start(path, now).unwrap_err(), "too many");
        let next = now + RECOVERY_PAUSE;
        assert_eq!(watches.take_due(next).len(), 1);
        has_one.set(true);
        watches.recover(next);
        assert_eq!(watches.take_due(next + QUIET).len(), 1, "it is read again");
        assert_eq!(watches.pause(next), None);
        // It goes back with the last file.
        watches.stop(path);
        assert!(watches.watcher.is_none());
    }

    #[test]
    fn a_file_is_watched_until_every_start_has_ended() {
        let now = Instant::now();
        let mut watches = Watches::new(|| Ok(Box::new(Nothing)));
        let path = Path::new("/d/a.rs");
        for _ in 0..2 {
            watches.start(path, now).unwrap();
        }
        watches.stop(path);
        assert!(watches.files.contains_key(path) && watches.folders.len() == 1);
        for _ in 0..2 {
            watches.stop(path);
            assert!(watches.files.is_empty() && watches.folders.is_empty());
        }
    }
}
