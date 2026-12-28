//! Tells when files of a project change, so that it has to be read again.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::ErrorKind,
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::{after, bounded, never, select};
use notify::{
    Event, EventKind, RecursiveMode,
    event::{CreateKind, ModifyKind, RemoveKind, RenameMode},
};
use retrowork_host::{
    RawPath,
    files::{Files, Identity, Kind, Moment, Watcher},
    place::Place,
    work::{Link, Lost, Work},
};
use retrowork_platform::document_file;
use serde::{Deserialize, Serialize};

use super::{ANALYSIS, Changes, DISCOVER, FULL, TREE};
use crate::{Project, ProjectProvider, discovery::ProjectPaths, works};

/// The folders have to be watched anew. The window is not told this one.
const REWATCH: Changes = 256;
/// The system does not tell all changes. The window is not told this one either.
const WATCH_FAILED: Changes = 512;

/// How long further changes are collected after the first one.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// How often files are looked at whose changes the system may not tell.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Events that may wait. When there are more, everything counts as changed.
const MAX_EVENTS: usize = 1024;
/// The most folders that are watched.
pub(super) const MAX_FOLDERS: usize = 1024;
/// The most entries that are looked at to find them.
const MAX_ENTRIES: usize = 32_768;

/// Where the files are that matter to a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WatchPaths {
    /// The folders with its packages.
    roots: BTreeSet<PathBuf>,
    /// The files that the build tool reads to describe it. They need not exist.
    inputs: BTreeSet<PathBuf>,
    /// Where builds write, which does not matter.
    output: BTreeSet<PathBuf>,
}

/// Where the builds of a project leave their files.
pub(crate) fn output_folders(project: &Project) -> BTreeSet<PathBuf> {
    let packages = (project.units.iter()).filter_map(|unit| unit.manifest.parent());
    std::iter::once(project.root.as_path())
        .chain(packages)
        .map(|root| root.join("target"))
        .collect()
}

impl WatchPaths {
    pub(crate) fn new(
        project: &Project,
        paths: &ProjectPaths,
        provider: Option<&dyn ProjectProvider>,
        facts: &serde_json::Value,
    ) -> Self {
        let mut roots = BTreeSet::from([project.root.clone()]);
        for unit in &project.units {
            if let Some(parent) = unit.manifest.parent()
                && !parent.starts_with(&project.root)
            {
                roots.insert(parent.to_owned());
            }
        }
        let inputs = paths
            .manifests
            .values()
            .flatten()
            .cloned()
            .chain(provider.into_iter().flat_map(|provider| {
                provider
                    .discovery_inputs(project)
                    .into_iter()
                    .chain(provider.configuration_inputs(facts))
            }))
            .collect();
        Self {
            roots,
            inputs,
            output: output_folders(project),
        }
    }

    /// What an event means. `backing` are the files that inputs really are.
    fn changed(
        &self,
        event: &notify::Result<Event>,
        provider: Option<&dyn ProjectProvider>,
        backing: &BTreeSet<PathBuf>,
    ) -> Changes {
        let Ok(event) = event else {
            return TREE | DISCOVER | REWATCH | WATCH_FAILED;
        };
        if event.need_rescan()
            || event.paths.is_empty()
                && matches!(
                    event.kind,
                    EventKind::Any
                        | EventKind::Create(_)
                        | EventKind::Remove(_)
                        | EventKind::Modify(_)
                )
        {
            return FULL | REWATCH;
        }
        if matches!(event.kind, EventKind::Access(_)) {
            return 0;
        }
        let structure = matches!(
            event.kind,
            EventKind::Any
                | EventKind::Create(_)
                | EventKind::Remove(_)
                | EventKind::Modify(ModifyKind::Any | ModifyKind::Name(_))
        );
        event.paths.iter().fold(0, |flags, path| {
            if self.inputs.contains(path) || backing.contains(path) {
                return flags | FULL | if structure { REWATCH } else { 0 };
            }
            if structure
                && self
                    .inputs
                    .iter()
                    .chain(backing)
                    .any(|file| file.starts_with(path))
            {
                return flags | FULL | REWATCH;
            }
            let Some(relative) = self.relative_to_root(path) else {
                return flags;
            };
            if relative.as_os_str().is_empty() {
                return flags | if structure { FULL | REWATCH } else { 0 };
            }
            if self.excluded(path, relative) {
                return flags;
            }
            if provider.is_some_and(|provider| provider.affects_discovery(path)) {
                return flags | FULL;
            }
            if structure {
                let directories_changed = !matches!(
                    event.kind,
                    EventKind::Create(CreateKind::File) | EventKind::Remove(RemoveKind::File)
                );
                flags | TREE | DISCOVER | if directories_changed { REWATCH } else { 0 }
            } else {
                flags
            }
        })
    }

    fn excluded(&self, path: &Path, relative: &Path) -> bool {
        self.output.iter().any(|output| path.starts_with(output))
            || relative
                .components()
                .any(|part| matches!(part.as_os_str().to_str(), Some(".git" | ".retrowork")))
    }

    /// The folders of the project and of its inputs, each before those in it, and at
    /// most `limit`. `visit` is called with each one before it is read, and returns
    /// whether it is taken care of. The second value tells whether all are.
    pub(super) fn folders(
        &self,
        files: &Files,
        limit: usize,
        backing: &BTreeSet<PathBuf>,
        mut visit: impl FnMut(&Path, Identity) -> ControlFlow<(), bool>,
    ) -> (BTreeSet<PathBuf>, bool) {
        let roots = self
            .roots
            .iter()
            .map(|path| (path.clone(), Some(path.clone())));
        let parents = self.inputs.iter().chain(backing).filter_map(|file| {
            let parent = file
                .parent()?
                .ancestors()
                .find(|folder| files.is_dir(folder))?;
            (!self.roots.iter().any(|root| parent.starts_with(root))
                || self
                    .relative_to_root(parent)
                    .is_some_and(|relative| self.excluded(parent, relative)))
            .then(|| (parent.to_owned(), None))
        });
        // The same parent may serve several inputs.
        let mut queued_parents = BTreeSet::new();
        let parents = parents.filter(|(parent, _)| queued_parents.insert(parent.clone()));
        let mut queue: VecDeque<_> = roots.chain(parents).take(limit + 1).collect();
        let mut complete = queue.len() <= limit;
        queue.truncate(limit);
        let mut entries = 0;
        let mut found = BTreeSet::new();
        while let Some((path, root)) = queue.pop_front() {
            if found.contains(&path) {
                continue;
            }
            if found.len() == limit {
                return (found, false);
            }
            let folder = files.symlink_metadata(&path).ok();
            let Some(folder) = folder.filter(|folder| folder.is_dir()) else {
                complete = false;
                continue;
            };
            found.insert(path.clone());
            let ControlFlow::Continue(covered) = visit(&path, folder.identity) else {
                return (found, false);
            };
            complete &= covered;
            // A replacement between reading metadata and attaching the watch
            // must not make this walk look complete.
            if !(files.symlink_metadata(&path))
                .is_ok_and(|current| current.is_dir() && current.identity == folder.identity)
            {
                complete = false;
                continue;
            }
            let Some(root) = root else { continue };
            let Ok(children) = files.read_dir(&path) else {
                complete = false;
                continue;
            };
            for entry in children {
                entries += 1;
                if entries > MAX_ENTRIES {
                    return (found, false);
                }
                let Ok(entry) = entry else {
                    complete = false;
                    continue;
                };
                if entry.kind != Kind::Folder {
                    continue;
                }
                let child = path.join(entry.name);
                if self.excluded(&child, child.strip_prefix(&root).expect("child of root")) {
                    continue;
                }
                if queue.len() + found.len() < limit {
                    queue.push_back((child, Some(root.clone())));
                } else {
                    complete = false;
                }
            }
        }
        // Explicit inputs reached through a skipped directory still need polling.
        complete &= self.inputs.iter().chain(backing).all(|file| {
            file.parent()
                .is_none_or(|parent| found.contains(parent) || !files.is_dir(parent))
        });
        (found, complete)
    }

    fn relative_to_root<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        self.roots
            .iter()
            .find_map(|root| path.strip_prefix(root).ok())
    }

    /// The files that inputs really are, where links lead to them. A missing input is
    /// noticed in its folder. The second value is false if there is a link that leads
    /// nowhere, or a folder that cannot be read, as neither is noticed.
    fn resolve_inputs(&self, files: &Files) -> (BTreeSet<PathBuf>, bool) {
        let mut backing = BTreeSet::new();
        let mut resolved = true;
        for path in &self.inputs {
            let identity = document_file::identity(files, path);
            if identity != *path {
                backing.insert(identity);
            }
            if !files.is_file(path) {
                resolved &= path
                    .ancestors()
                    .find_map(|ancestor| match files.symlink_metadata(ancestor) {
                        Ok(found) => Some(!found.is_symlink()),
                        Err(error) if error.kind() == ErrorKind::NotFound => None,
                        Err(_) => Some(false),
                    })
                    .unwrap_or(false);
            }
        }
        (backing, resolved)
    }

    fn stamps(&self, files: &Files) -> Stamps {
        self.inputs
            .iter()
            .map(|path| (path.clone(), InputStamp::read(files, path)))
            .collect()
    }
}

/// How the inputs of a project were at one time.
type Stamps = BTreeMap<PathBuf, InputStamp>;

/// Is another one after each change of an input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct InputStamp {
    /// Its path without links.
    backing: RawPath,
    /// `None` without a file.
    file: Option<FileStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    identity: Identity,
    size: u64,
    modified: Moment,
}

impl InputStamp {
    fn read(files: &Files, path: &Path) -> Self {
        let backing = document_file::identity(files, path);
        let file = files.metadata(&backing).ok().map(|found| FileStamp {
            identity: found.identity,
            size: found.size,
            modified: found.modified,
        });
        Self {
            backing: backing.into(),
            file,
        }
    }
}

/// Tells what may have changed in a project, until the window ends it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct WatchProject {
    /// The id of the provider, unless the project has none.
    provider: Option<String>,
    paths: WatchPaths,
    /// How the inputs were when the project was read.
    stamps: Stamps,
}

impl WatchProject {
    /// Looks at the inputs before anything is read that a provider asks the tools.
    pub(crate) fn new(
        files: &Files,
        project: &Project,
        paths: &ProjectPaths,
        provider: Option<&dyn ProjectProvider>,
    ) -> Self {
        let paths = WatchPaths::new(project, paths, provider, &serde_json::Value::Null);
        Self {
            provider: provider.map(|provider| provider.id().into()),
            stamps: paths.stamps(files),
            paths,
        }
    }

    /// Adds the inputs that became known with `facts`.
    pub(crate) fn include_configuration(
        &mut self,
        files: &Files,
        provider: &dyn ProjectProvider,
        facts: &serde_json::Value,
    ) {
        for path in provider.configuration_inputs(facts) {
            if self.paths.inputs.insert(path.clone()) {
                let stamp = InputStamp::read(files, &path);
                self.stamps.insert(path, stamp);
            }
        }
    }
}

/// What [`WatchProject`] is asked for.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Follow {
    /// The project has its files here now.
    Paths(WatchPaths),
    /// Tells this together with what changes in the next moment.
    Look(Changes),
}

impl Work for WatchProject {
    const NAME: &'static str = "watch a project";
    type Request = Follow;
    type Event = Changes;
    /// Why the project is not watched any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Follow, Changes>) -> Self::Answer {
        let id = self.provider.as_deref();
        let provider = id.map(|id| works::provider(place, id)).transpose()?;
        let (send, events) = bounded(MAX_EVENTS);
        let has_lost = Arc::new(AtomicBool::new(false));
        let loses = Arc::clone(&has_lost);
        let handler = move |event| {
            if send.try_send(event).is_err() {
                loses.store(true, Ordering::Release);
            }
        };
        let mut watch = Watch {
            files: place.files(),
            new_watcher: &|| place.files().watcher(Box::new(handler.clone())).ok(),
            watcher: None,
            provider,
            paths: self.paths,
            stamps: self.stamps,
            backing: BTreeSet::new(),
            folders: Folders::default(),
            invalidated: Invalidations::default(),
            is_complete: false,
            has_failed: false,
            next_poll: Instant::now() + POLL_INTERVAL,
            changes: 0,
        };
        watch.register();
        let mut due = None;
        loop {
            if has_lost.swap(false, Ordering::AcqRel) {
                watch.lose_events();
            }
            let now = Instant::now();
            watch.poll(now);
            // Counted from the first change, as writes may never stop.
            let end = (watch.changes != 0).then(|| *due.get_or_insert(now + DEBOUNCE));
            if end.is_some_and(|end| end <= now) {
                due = None;
                let changes = watch.update();
                if changes != 0 {
                    link.tell(changes);
                }
                continue;
            }
            let next = end
                .into_iter()
                .chain(watch.polls().then_some(watch.next_poll));
            let pause = next.min().map(|next| next.saturating_duration_since(now));
            let pause = pause.map_or_else(never, after);
            select! {
                recv(link.requests()) -> request => match request {
                    Ok(request) => watch.take(request),
                    Err(_) => return Ok(()),
                },
                recv(events) -> event => {
                    watch.mark(&event.expect("the watcher has the other end"));
                }
                recv(pause) -> _ => {}
            }
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Follows the files of a project.
struct Watch<'a> {
    files: &'a Files,
    provider: Option<&'a Arc<dyn ProjectProvider>>,
    new_watcher: &'a dyn Fn() -> Option<Box<dyn Watcher>>,
    /// `None` when the system has none left.
    watcher: Option<Box<dyn Watcher>>,
    paths: WatchPaths,
    stamps: Stamps,
    /// The files that inputs really are.
    backing: BTreeSet<PathBuf>,
    folders: Folders,
    /// The folders whose watch may be gone.
    invalidated: Invalidations,
    /// Whether the system tells every change.
    is_complete: bool,
    /// Whether the system has failed to tell one.
    has_failed: bool,
    next_poll: Instant,
    /// What was not told yet.
    changes: Changes,
}

impl Watch<'_> {
    fn take(&mut self, request: Follow) {
        match request {
            Follow::Paths(paths) if self.paths != paths => {
                self.paths = paths;
                self.changes |= TREE | DISCOVER | REWATCH;
            }
            Follow::Paths(_) => {}
            Follow::Look(changes) => self.changes |= changes,
        }
    }

    fn mark(&mut self, event: &notify::Result<Event>) {
        let provider = self.provider.map(|provider| &**provider);
        let changes = self.paths.changed(event, provider, &self.backing);
        if changes & REWATCH != 0 {
            self.invalidated.record(event);
        }
        self.changes |= changes;
    }

    /// Anything may have changed.
    fn lose_events(&mut self) {
        self.invalidated = Invalidations::All;
        self.changes |= FULL | REWATCH;
    }

    /// Whether there can be changes that the system does not tell. The real path of an
    /// input does not show whether all links that lead to it are watched.
    fn polls(&self) -> bool {
        !self.is_complete || (self.stamps.iter()).any(|(path, stamp)| **path != *stamp.backing)
    }

    /// Looks at the inputs if it is time to.
    fn poll(&mut self, now: Instant) {
        if !self.polls() || now < self.next_poll {
            return;
        }
        let changes = self.compare();
        if !self.is_complete || changes & ANALYSIS != 0 {
            self.changes |= changes | REWATCH;
        }
        self.next_poll = now + POLL_INTERVAL;
    }

    /// Tells whether an input has changed. Of other files that is not known.
    fn compare(&mut self) -> Changes {
        let current = self.paths.stamps(self.files);
        let is_same = self.stamps == current;
        self.stamps = current;
        if is_same {
            TREE | DISCOVER
        } else {
            FULL | REWATCH
        }
    }

    /// Follows the files as they are now, if they may be others than before. Returns
    /// what the window is to be told.
    fn update(&mut self) -> Changes {
        let changes = std::mem::take(&mut self.changes);
        if let Some(watcher) = &mut self.watcher {
            let invalidated = std::mem::take(&mut self.invalidated);
            self.folders.invalidate(&invalidated, watcher.as_mut());
        }
        let mut is_moved = changes & REWATCH != 0;
        if !is_moved && changes & ANALYSIS != 0 {
            let current = self.paths.stamps(self.files);
            is_moved = current.iter().any(|(path, stamp)| {
                (self.stamps.get(path)).is_none_or(|before| before.backing != stamp.backing)
            });
            if !is_moved {
                self.stamps = current;
            }
        }
        if is_moved {
            self.register();
        }
        if changes & WATCH_FAILED != 0 {
            // Other tools may have missed something, too, but only the first time.
            let analysis = if self.has_failed { 0 } else { ANALYSIS };
            self.changes |= self.compare() | analysis;
            self.has_failed = true;
        }
        self.is_complete &= !self.has_failed;
        let told = (changes | self.changes) & FULL;
        // It may have to be registered once more.
        self.changes &= !FULL;
        told
    }

    /// Watches the folders of the project and its inputs. The project has to be read
    /// once more after that, because it can have changed before.
    fn register(&mut self) {
        if self.watcher.is_none() {
            self.watcher = (self.new_watcher)();
        }
        let (backing, is_resolved) = self.paths.resolve_inputs(self.files);
        self.backing = backing;
        let is_watched = self.watcher.as_mut().is_some_and(|watcher| {
            (self.folders).follow(self.files, &self.paths, &self.backing, watcher.as_mut())
        });
        // An input that only `facts` tell was first looked at after the tools were
        // asked. So also equal stamps do not show that the tools have read it as it is.
        let current = self.paths.stamps(self.files);
        let is_changed = (current.iter())
            .any(|(path, after)| self.stamps.get(path).is_some_and(|before| before != after));
        self.stamps = current;
        self.changes |= if is_changed { FULL } else { TREE | DISCOVER };
        self.is_complete = is_watched && is_resolved;
        if self.is_complete {
            // A link may have changed before its folder was watched.
            let (backing, is_resolved) = self.paths.resolve_inputs(self.files);
            if !is_resolved || backing != self.backing {
                self.changes |= FULL | REWATCH;
                self.is_complete = false;
            }
        }
    }
}

/// Folders whose watch the system may have dropped.
#[derive(Default)]
enum Invalidations {
    #[default]
    None,
    /// These, and those in them.
    Paths(BTreeSet<PathBuf>),
    All,
}

impl Invalidations {
    fn record(&mut self, event: &notify::Result<Event>) {
        let Ok(event) = event else {
            *self = Self::All;
            return;
        };
        if event.need_rescan()
            || event.paths.is_empty()
            || matches!(
                event.kind,
                EventKind::Any | EventKind::Modify(ModifyKind::Any)
            )
        {
            *self = Self::All;
            return;
        }
        let affected = match event.kind {
            EventKind::Remove(RemoveKind::File) => return,
            EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Name(RenameMode::Any | RenameMode::Other)) => {
                &event.paths[..]
            }
            // For paired renames only the old path may have lost a watch.
            EventKind::Modify(ModifyKind::Name(RenameMode::From | RenameMode::Both)) => {
                &event.paths[..1]
            }
            _ => return,
        };
        if matches!(self, Self::All) {
            return;
        }
        if matches!(self, Self::None) {
            *self = Self::Paths(BTreeSet::new());
        }
        if let Self::Paths(paths) = self {
            for path in affected {
                paths.insert(path.clone());
                if paths.len() > MAX_FOLDERS {
                    *self = Self::All;
                    break;
                }
            }
        }
    }

    fn contains(&self, folder: &Path) -> bool {
        match self {
            Self::None => false,
            Self::Paths(paths) => folder.ancestors().any(|ancestor| paths.contains(ancestor)),
            Self::All => true,
        }
    }
}

/// The watched folders. Each is known by its identity, so that one that takes the
/// place of another gets a watch of its own.
#[derive(Default)]
struct Folders {
    registered: BTreeMap<PathBuf, Identity>,
    failed: BTreeMap<PathBuf, Identity>,
}

impl Folders {
    /// Watches the folders of a project, and no others any more. Returns whether all
    /// of them are watched.
    fn follow(
        &mut self,
        files: &Files,
        paths: &WatchPaths,
        backing: &BTreeSet<PathBuf>,
        watcher: &mut dyn Watcher,
    ) -> bool {
        let (folders, complete) = paths.folders(files, MAX_FOLDERS, backing, |path, identity| {
            ControlFlow::Continue(self.ensure(watcher, path, identity))
        });
        self.registered.retain(|path, _| {
            if folders.contains(path) {
                return true;
            }
            let _ = watcher.unwatch(path);
            false
        });
        self.failed.retain(|path, _| folders.contains(path));
        complete
    }

    fn invalidate(&mut self, changes: &Invalidations, watcher: &mut dyn Watcher) {
        self.registered.retain(|path, _| {
            if !changes.contains(path) {
                return true;
            }
            let _ = watcher.unwatch(path);
            false
        });
        self.failed.retain(|path, _| !changes.contains(path));
    }

    fn ensure(&mut self, watcher: &mut dyn Watcher, path: &Path, identity: Identity) -> bool {
        if self.registered.get(path) == Some(&identity) {
            return true;
        }
        if self.failed.get(path) == Some(&identity) {
            return false;
        }
        if self.registered.remove(path).is_some() {
            let _ = watcher.unwatch(path);
        }
        self.failed.remove(path);
        if self.registered.len() == MAX_FOLDERS {
            return false;
        }
        if watcher.watch(path, RecursiveMode::NonRecursive).is_ok() {
            self.registered.insert(path.to_owned(), identity);
            true
        } else {
            self.failed.insert(path.to_owned(), identity);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::Flag;
    use retrowork_host::files::Disk;
    use std::{fs, os::unix::fs::symlink, sync::mpsc};

    fn disk() -> Files {
        Arc::new(Disk)
    }

    fn watch<'a>(
        files: &'a Files,
        paths: WatchPaths,
        new_watcher: &'a dyn Fn() -> Option<Box<dyn Watcher>>,
    ) -> Watch<'a> {
        Watch {
            files,
            provider: None,
            new_watcher,
            watcher: None,
            stamps: paths.stamps(files),
            paths,
            backing: BTreeSet::new(),
            folders: Folders::default(),
            invalidated: Invalidations::default(),
            is_complete: false,
            has_failed: false,
            next_poll: Instant::now(),
            changes: 0,
        }
    }

    #[test]
    fn a_visit_can_end_the_search_for_folders() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        fs::create_dir(root.join("child")).unwrap();
        let paths = WatchPaths {
            roots: BTreeSet::from([root.clone()]),
            inputs: BTreeSet::new(),
            output: BTreeSet::new(),
        };
        let end = |_: &Path, _| ControlFlow::Break(());
        let (folders, complete) = paths.folders(&disk(), 2, &BTreeSet::new(), end);
        assert_eq!(folders, BTreeSet::from([root]));
        assert!(!complete);
    }

    #[test]
    fn what_changes_before_its_folder_is_watched_is_read_again() {
        for changes_input in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let input = root.join("config.toml");
            fs::write(&input, "").unwrap();
            let paths = WatchPaths {
                roots: BTreeSet::from([root]),
                inputs: BTreeSet::from([input.clone()]),
                output: BTreeSet::new(),
            };
            let new_watcher = || -> Option<Box<dyn Watcher>> {
                if changes_input {
                    fs::write(&input, "changed").unwrap();
                }
                Some(Box::new(RecordingWatcher::default()))
            };
            let files = disk();
            let mut watch = watch(&files, paths, &new_watcher);
            watch.register();
            let expected = match changes_input {
                true => FULL,
                false => TREE | DISCOVER,
            };
            assert_eq!(watch.changes, expected);
            assert!(!watch.polls());
        }
    }

    #[test]
    fn watcher_classifies_input_replacements_renames_and_event_loss() {
        let root = PathBuf::from("/work");
        let lockfile = root.join("Cargo.lock");
        let paths = WatchPaths {
            roots: BTreeSet::from([root.clone()]),
            inputs: BTreeSet::from([lockfile.clone()]),
            output: BTreeSet::from([root.join("target")]),
        };
        let rename = || Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)));
        assert_eq!(
            paths.changed(
                &Ok(rename().add_path(root.join("new.lock")).add_path(lockfile)),
                None,
                &BTreeSet::new()
            ),
            FULL | REWATCH
        );
        assert_eq!(
            paths.changed(
                &Ok(rename()
                    .add_path(root.join("src/old.rs"))
                    .add_path(root.join("src/new.rs"))),
                None,
                &BTreeSet::new()
            ),
            TREE | DISCOVER | REWATCH
        );
        assert_eq!(
            paths.changed(
                &Ok(rename().add_path(root.join("target/output"))),
                None,
                &BTreeSet::new()
            ),
            0
        );
        assert_eq!(
            paths.changed(
                &Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
                None,
                &BTreeSet::new()
            ),
            FULL | REWATCH
        );
        assert_eq!(
            paths.changed(
                &Err(notify::Error::generic("events lost")),
                None,
                &BTreeSet::new()
            ),
            TREE | DISCOVER | REWATCH | WATCH_FAILED
        );
    }

    #[test]
    fn invalidations_include_moved_descendants_and_discard_the_set_on_event_loss() {
        let moved = Path::new("/work/src");
        let other = Path::new("/work/tests");
        let mut invalidated = Invalidations::default();
        invalidated.record(&Ok(Event::new(EventKind::Modify(ModifyKind::Name(
            RenameMode::From,
        )))
        .add_path(moved.into())));
        assert!(invalidated.contains(moved));
        assert!(invalidated.contains(&moved.join("nested")));
        assert!(!invalidated.contains(other));
        invalidated.record(&Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        assert!(invalidated.contains(other));
    }

    #[test]
    fn input_poll_detects_a_new_backing_path_with_the_same_file_stamp() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        let link = temp.path().join("config.toml");
        fs::write(&first, "").unwrap();
        fs::hard_link(&first, &second).unwrap();
        symlink(first, &link).unwrap();
        let paths = WatchPaths {
            roots: BTreeSet::new(),
            inputs: BTreeSet::from([link.clone()]),
            output: BTreeSet::new(),
        };
        let files = disk();
        let mut watch = watch(&files, paths, &|| None);
        fs::remove_file(&link).unwrap();
        symlink(second, &link).unwrap();
        assert!(watch.stamps[&link].file == watch.paths.stamps(&files)[&link].file);
        assert_eq!(watch.compare(), FULL | REWATCH);
        assert_eq!(watch.compare(), TREE | DISCOVER);
    }

    #[derive(Default)]
    struct RecordingWatcher {
        fail: PathBuf,
        added: Vec<PathBuf>,
        removed: Vec<PathBuf>,
        create_before_watch: Option<(PathBuf, PathBuf)>,
        backend: Option<Box<dyn Watcher>>,
    }

    impl Watcher for RecordingWatcher {
        fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
            assert_eq!(mode, RecursiveMode::NonRecursive);
            self.added.push(path.to_owned());
            if self
                .create_before_watch
                .as_ref()
                .is_some_and(|(parent, _)| parent == path)
            {
                let (_, child) = self.create_before_watch.take().unwrap();
                fs::create_dir(child).unwrap();
            }
            if path == self.fail {
                return Err(notify::Error::generic("watch limit"));
            }
            if let Some(backend) = &mut self.backend {
                backend.watch(path, mode)?;
            }
            Ok(())
        }

        fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
            self.removed.push(path.to_owned());
            if let Some(backend) = &mut self.backend {
                backend.unwatch(path)?;
            }
            Ok(())
        }
    }

    #[test]
    fn child_created_before_parent_watch_sends_file_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let child = root.join("new");
        let paths = WatchPaths {
            roots: BTreeSet::from([root.clone()]),
            inputs: BTreeSet::new(),
            output: BTreeSet::new(),
        };
        let backing = BTreeSet::new();
        let (send, receive) = mpsc::channel();
        let observed = paths.clone();
        let files = disk();
        let tell = move |event: notify::Result<Event>| {
            if let Ok(event) = event
                && matches!(event.kind, EventKind::Create(_))
            {
                let flags = observed.changed(&Ok(event.clone()), None, &BTreeSet::new());
                let _ = send.send((event.paths, flags));
            }
        };
        let backend = files.watcher(Box::new(tell)).unwrap();
        let mut watcher = RecordingWatcher {
            create_before_watch: Some((root.clone(), child.clone())),
            backend: Some(backend),
            ..Default::default()
        };
        let mut watches = Folders::default();
        assert!(watches.follow(&files, &paths, &backing, &mut watcher));
        assert_eq!(watcher.added, [root, child.clone()]);
        let file = child.join("new.rs");
        fs::write(&file, "fn main() {}").unwrap();
        let (changed, flags) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(changed.contains(&file));
        assert_eq!(flags & (TREE | DISCOVER), TREE | DISCOVER);
    }

    #[test]
    fn bounded_watches_prune_outputs_and_follow_replacements_with_an_incomplete_set() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        let external = temp.path().join("external-member");
        let cargo = root.join(".cargo");
        let config = cargo.join("config.toml");
        let failed = root.join("unwatched");
        for directory in [
            &cargo,
            &failed,
            &external.join("src"),
            &root.join("target/huge"),
            &root.join(".git/objects"),
            &root.join(".retrowork/state"),
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        symlink(&external, root.join("link")).unwrap();
        fs::write(&config, "[build]\nincremental = true\n").unwrap();
        let paths = WatchPaths {
            roots: BTreeSet::from([root.clone(), external.clone()]),
            inputs: BTreeSet::from([config.clone()]),
            output: BTreeSet::from([root.join("target")]),
        };
        let files = disk();
        let visit = |_: &Path, _| ControlFlow::Continue(true);
        assert!(!paths.folders(&files, 1, &BTreeSet::new(), visit).1);
        let mut watch = watch(&files, paths.clone(), &|| None);
        let mut watcher = RecordingWatcher {
            fail: failed.clone(),
            ..Default::default()
        };
        let mut watches = Folders::default();
        assert!(!watches.follow(&files, &paths, &BTreeSet::new(), &mut watcher));
        assert_eq!(
            watches.registered.keys().cloned().collect::<BTreeSet<_>>(),
            BTreeSet::from([
                root.clone(),
                cargo.clone(),
                external.clone(),
                external.join("src")
            ])
        );
        let first = watcher.added.len();
        assert_eq!(watch.compare(), TREE | DISCOVER);
        let lost = paths.changed(
            &Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            None,
            &BTreeSet::new(),
        );
        assert_eq!(lost, FULL | REWATCH);
        assert!(!watches.follow(&files, &paths, &BTreeSet::new(), &mut watcher));
        assert_eq!(watcher.added.len(), first);

        let retired = root.join("retired");
        let replacement = root.join("replacement");
        fs::create_dir(&replacement).unwrap();
        fs::write(
            replacement.join("config.toml"),
            "[build]\nincremental = false\n",
        )
        .unwrap();
        fs::rename(&cargo, &retired).unwrap();
        fs::rename(&replacement, &cargo).unwrap();
        let rename = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(replacement)
            .add_path(cargo.clone());
        assert_eq!(
            paths.changed(&Ok(rename), None, &BTreeSet::new()),
            FULL | REWATCH
        );
        assert_eq!(watch.compare(), FULL | REWATCH);
        assert_eq!(watch.compare(), TREE | DISCOVER);
        let added = external.join("new");
        fs::create_dir(&added).unwrap();
        assert!(!watches.follow(&files, &paths, &BTreeSet::new(), &mut watcher));
        assert_eq!(watcher.removed.as_slice(), std::slice::from_ref(&cargo));
        assert!(watches.registered.contains_key(&added));
        assert_eq!(
            watcher.added.iter().filter(|path| **path == cargo).count(),
            2
        );
        assert_eq!(
            watcher.added.iter().filter(|path| **path == failed).count(),
            1
        );
    }
}
