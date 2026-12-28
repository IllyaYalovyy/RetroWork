//! Background reconciliation of already open projects.

use super::*;
use notify::{Event, EventKind, RecursiveMode};
use retrowork_host::work::Cancellation;
use std::{
    fs,
    ops::ControlFlow,
    os::unix::fs::MetadataExt,
    sync::{Mutex, atomic::AtomicU16, mpsc},
    time::Instant,
};

const TREE: u16 = 1;
const DISCOVER: u16 = 2;
const ANALYSIS: u16 = 4;
const REWATCH: u16 = 8;
const MANUAL: u16 = 16;
const FULL: u16 = TREE | DISCOVER | ANALYSIS;
const CARGO_INPUTS: u16 = 256;
const DEBOUNCE: Duration = Duration::from_millis(250);
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const MAX_WATCH_DIRECTORIES: usize = 1024;
const MAX_WALK_ENTRIES: usize = 32_768;

/// Records whether each examined directory is a Cargo package. Missing entries are unknown.
pub(super) type CargoBoundaries = BTreeMap<PathBuf, bool>;

/// The effect to apply once discovery knows whether a file belongs to this project.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CargoSourceChange {
    Open,
    Changed,
    Saved,
}

/// Saves and other disk changes keep their original order through the ownership probe.
#[derive(Default)]
pub(super) struct PendingCargoSource {
    pub(super) revision: u64,
    pub(super) save_revision: u64,
}

pub(super) struct CargoDocument {
    pub(super) owned: bool,
    published: u64,
}

fn is_cargo_boundary(directory: &Path) -> bool {
    // An unreadable manifest is a boundary until its ownership can be confirmed.
    match fs::metadata(directory.join("Cargo.toml")) {
        Ok(metadata) => metadata.is_file(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

fn read_cargo_boundaries(
    directories: impl IntoIterator<Item = PathBuf>,
    cancellation: &Cancellation,
) -> CargoBoundaries {
    let mut boundaries = CargoBoundaries::new();
    for directory in directories {
        if cancellation.is_cancelled() {
            break;
        }
        let package = is_cargo_boundary(&directory);
        boundaries.insert(directory, package);
    }
    boundaries
}

/// Finds Cargo boundaries during project discovery using the same bounded walk as the watcher.
pub(super) fn cargo_package_boundaries(
    project: &Project,
    paths: &discovery::ProjectPaths,
    cancellation: &Cancellation,
) -> CargoBoundaries {
    let workspace = WatchPaths::new(project, paths, None, &serde_json::Value::Null);
    let mut packages = CargoBoundaries::new();
    workspace.directories(MAX_WATCH_DIRECTORIES, &BTreeSet::new(), |path, _| {
        if cancellation.is_cancelled() {
            return ControlFlow::Break(());
        }
        packages.insert(path.to_owned(), is_cargo_boundary(path));
        ControlFlow::Continue(true)
    });
    packages
}

/// Where the builds of a project leave their files.
pub(super) fn output_folders(project: &Project) -> BTreeSet<PathBuf> {
    let packages = (project.units.iter()).filter_map(|unit| unit.manifest.parent());
    std::iter::once(project.root.as_path())
        .chain(packages)
        .map(|root| root.join("target"))
        .collect()
}

#[derive(Clone, PartialEq, Eq)]
struct WatchPaths {
    roots: BTreeSet<PathBuf>,
    files: BTreeSet<PathBuf>,
    output: BTreeSet<PathBuf>,
}

impl WatchPaths {
    fn new(
        project: &Project,
        paths: &discovery::ProjectPaths,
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
        let files = paths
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
            files,
            output: output_folders(project),
        }
    }

    fn changed(
        &self,
        event: &notify::Result<Event>,
        provider: Option<&dyn ProjectProvider>,
        backing: &BTreeSet<PathBuf>,
    ) -> u16 {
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
                | EventKind::Modify(
                    notify::event::ModifyKind::Any | notify::event::ModifyKind::Name(_)
                )
        );
        event.paths.iter().fold(0, |flags, path| {
            if self.files.contains(path) || backing.contains(path) {
                return flags | FULL | if structure { REWATCH } else { 0 };
            }
            if structure
                && self
                    .files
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
                    EventKind::Create(notify::event::CreateKind::File)
                        | EventKind::Remove(notify::event::RemoveKind::File)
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

    /// Visits directories before reading their children, within the walk limits.
    fn directories(
        &self,
        limit: usize,
        backing: &BTreeSet<PathBuf>,
        mut watch: impl FnMut(&Path, (u64, u64)) -> ControlFlow<(), bool>,
    ) -> (BTreeSet<PathBuf>, bool) {
        let roots = self
            .roots
            .iter()
            .map(|path| (path.clone(), Some(path.clone())));
        let parents = self.files.iter().chain(backing).filter_map(|file| {
            let parent = file.parent()?.ancestors().find(|path| path.is_dir())?;
            (!self.roots.iter().any(|root| parent.starts_with(root))
                || self
                    .relative_to_root(parent)
                    .is_some_and(|relative| self.excluded(parent, relative)))
            .then(|| (parent.to_owned(), None))
        });
        // The same parent may serve several inputs.
        let mut queued_parents = BTreeSet::new();
        let parents = parents.filter(|(parent, _)| queued_parents.insert(parent.clone()));
        let mut queue: std::collections::VecDeque<_> =
            roots.chain(parents).take(limit + 1).collect();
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
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => meta,
                _ => {
                    complete = false;
                    continue;
                }
            };
            let identity = (meta.dev(), meta.ino());
            found.insert(path.clone());
            let ControlFlow::Continue(covered) = watch(&path, identity) else {
                return (found, false);
            };
            complete &= covered;
            // A replacement between reading metadata and attaching the watch
            // must not make this walk look complete.
            if !fs::symlink_metadata(&path)
                .is_ok_and(|current| current.is_dir() && (current.dev(), current.ino()) == identity)
            {
                complete = false;
                continue;
            }
            let Some(root) = root else { continue };
            let Ok(children) = fs::read_dir(&path) else {
                complete = false;
                continue;
            };
            for entry in children {
                entries += 1;
                if entries > MAX_WALK_ENTRIES {
                    return (found, false);
                }
                let Ok(entry) = entry else {
                    complete = false;
                    continue;
                };
                let child = entry.path();
                if self.excluded(&child, child.strip_prefix(&root).expect("child of root")) {
                    continue;
                }
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() && queue.len() + found.len() < limit => {
                        queue.push_back((child, Some(root.clone())));
                    }
                    Ok(kind) if kind.is_dir() => complete = false,
                    Ok(_) => {}
                    Err(_) => complete = false,
                }
            }
        }
        // Explicit inputs reached through a skipped directory still need polling.
        complete &= self.files.iter().chain(backing).all(|file| {
            file.parent()
                .is_none_or(|parent| found.contains(parent) || !parent.is_dir())
        });
        (found, complete)
    }

    fn relative_to_root<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        self.roots
            .iter()
            .find_map(|root| path.strip_prefix(root).ok())
    }

    /// Resolves explicitly declared inputs on the watcher thread. Missing
    /// optional inputs are covered by their logical parents. A dangling
    /// link or inaccessible input also needs polling.
    fn resolve_inputs(&self) -> (BTreeSet<PathBuf>, bool) {
        let mut backing = BTreeSet::new();
        let mut resolved = true;
        for path in &self.files {
            let identity = retrowork_platform::document_file::identity(
                retrowork_platform::here().files(),
                path,
            );
            if identity != *path {
                backing.insert(identity);
            }
            if !path.is_file() {
                resolved &= path
                    .ancestors()
                    .find_map(|ancestor| match fs::symlink_metadata(ancestor) {
                        Ok(meta) => Some(!meta.is_symlink()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                        Err(_) => Some(false),
                    })
                    .unwrap_or(false);
            }
        }
        (backing, resolved)
    }

    /// Detects changes in both the resolved input name and the physical file.
    fn input_stamps(&self) -> BTreeMap<PathBuf, InputStamp> {
        self.files
            .iter()
            .map(|path| (path.clone(), InputStamp::read(path)))
            .collect()
    }

    fn poll(&self, previous: &mut BTreeMap<PathBuf, InputStamp>) -> u16 {
        let current = self.input_stamps();
        let flags = if *previous == current {
            TREE | DISCOVER
        } else {
            FULL | REWATCH
        };
        *previous = current;
        flags
    }
}

#[derive(PartialEq, Eq)]
struct InputStamp {
    backing: PathBuf,
    file: Option<FileStamp>,
}

impl InputStamp {
    fn read(path: &Path) -> Self {
        let backing =
            retrowork_platform::document_file::identity(retrowork_platform::here().files(), path);
        let file = fs::metadata(&backing).ok().map(|meta| FileStamp {
            identity: (meta.dev(), meta.ino()),
            size: meta.len(),
            modified: meta.modified().ok(),
        });
        Self { backing, file }
    }
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    identity: (u64, u64),
    size: u64,
    modified: Option<std::time::SystemTime>,
}

/// Paths whose watches the backend may have removed. An empty path list is
/// idle. Unknown or excessive changes discard the bounded watch set.
#[derive(Default)]
enum Invalidations {
    #[default]
    None,
    Paths(BTreeSet<PathBuf>),
    All,
}

impl Invalidations {
    fn record(&mut self, event: &notify::Result<Event>) {
        use notify::event::{ModifyKind, RemoveKind, RenameMode};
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
                if paths.len() > MAX_WATCH_DIRECTORIES {
                    *self = Self::All;
                    break;
                }
            }
        }
    }

    fn contains(&self, directory: &Path) -> bool {
        match self {
            Self::None => false,
            Self::Paths(paths) => directory
                .ancestors()
                .any(|ancestor| paths.contains(ancestor)),
            Self::All => true,
        }
    }
}

/// Maintains nonrecursive watches by directory identity so an atomic replacement
/// at an existing path gets a new watch.
#[derive(Default)]
struct Directories {
    registered: BTreeMap<PathBuf, (u64, u64)>,
    failed: BTreeMap<PathBuf, (u64, u64)>,
}

impl Directories {
    fn follow(
        &mut self,
        paths: &WatchPaths,
        backing: &BTreeSet<PathBuf>,
        watcher: &mut dyn notify::Watcher,
    ) -> bool {
        let (directories, complete) =
            paths.directories(MAX_WATCH_DIRECTORIES, backing, |path, identity| {
                ControlFlow::Continue(self.ensure(watcher, path, identity))
            });
        self.registered.retain(|path, _| {
            if directories.contains(path) {
                return true;
            }
            let _ = watcher.unwatch(path);
            false
        });
        self.failed.retain(|path, _| directories.contains(path));
        complete
    }

    fn invalidate(&mut self, changes: &Invalidations, watcher: &mut dyn notify::Watcher) {
        self.registered.retain(|path, _| {
            if !changes.contains(path) {
                return true;
            }
            let _ = watcher.unwatch(path);
            false
        });
        self.failed.retain(|path, _| !changes.contains(path));
    }

    fn ensure(
        &mut self,
        watcher: &mut dyn notify::Watcher,
        path: &Path,
        identity: (u64, u64),
    ) -> bool {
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
        if self.registered.len() == MAX_WATCH_DIRECTORIES {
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

struct WatchSignals {
    paths: Mutex<WatchPaths>,
    backing: Mutex<BTreeSet<PathBuf>>,
    invalidated: Mutex<Invalidations>,
    changes: AtomicU16,
    #[cfg(test)]
    before_registration: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl WatchSignals {
    fn paths(&self) -> WatchPaths {
        self.paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    fn register(
        &self,
        paths: &WatchPaths,
        stamps: &mut BTreeMap<PathBuf, InputStamp>,
        directories: &mut Directories,
        watcher: Option<&mut notify::RecommendedWatcher>,
    ) -> bool {
        #[cfg(test)]
        if let Some(before_registration) = self.before_registration.lock().unwrap().take() {
            before_registration();
        }
        let (backing, resolved) = paths.resolve_inputs();
        *self
            .backing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = backing.clone();
        let complete = watcher.is_some_and(|watcher| directories.follow(paths, &backing, watcher));
        // A manual reload can finish while watches are unavailable. Reread the
        // tree and compare retained inputs to catch edits that had no watch.
        let current = paths.input_stamps();
        let changed = current
            .iter()
            .any(|(path, after)| stamps.get(path).is_some_and(|before| before != after));
        *stamps = current;
        // Facts-dependent paths are first sampled after the tool query.
        // Even unchanged stamps need a read with the new watches attached.
        let catch_up = if changed { FULL } else { TREE | DISCOVER };
        self.changes.fetch_or(catch_up, Ordering::AcqRel);
        if complete && resolved && paths.resolve_inputs() != (backing, true) {
            // The link may have changed before its parent watch was installed.
            self.changes.fetch_or(FULL | REWATCH, Ordering::AcqRel);
            return false;
        }
        complete && resolved
    }
}

/// The inputs sampled on the discovery worker before the session becomes visible.
pub(super) struct InitialWatch {
    paths: WatchPaths,
    stamps: BTreeMap<PathBuf, InputStamp>,
}

impl InitialWatch {
    pub(super) fn capture(
        project: &Project,
        paths: &discovery::ProjectPaths,
        provider: Option<&dyn ProjectProvider>,
    ) -> Self {
        let paths = WatchPaths::new(project, paths, provider, &serde_json::Value::Null);
        let stamps = paths.input_stamps();
        Self { paths, stamps }
    }

    /// Adds facts-dependent inputs while retaining samples made before the fact queries.
    pub(super) fn include_configuration(
        &mut self,
        provider: &dyn ProjectProvider,
        facts: &serde_json::Value,
    ) {
        for path in provider.configuration_inputs(facts) {
            if self.paths.files.insert(path.clone()) {
                let stamp = InputStamp::read(&path);
                self.stamps.insert(path, stamp);
            }
        }
    }
}

/// One debouncer and watcher per open project. The wake channel retains only one signal.
struct Watch {
    signals: Arc<WatchSignals>,
    wake: mpsc::SyncSender<()>,
}

impl Watch {
    fn start(
        session: &Session,
        initial: InitialWatch,
        inbox: retrowork_platform::Inbox,
    ) -> std::io::Result<Self> {
        let id = session.id;
        let provider = session
            .current
            .as_ref()
            .and_then(|current| current.provider.clone());
        let InitialWatch { paths, mut stamps } = initial;
        let signals = Arc::new(WatchSignals {
            paths: Mutex::new(paths),
            backing: Mutex::default(),
            invalidated: Mutex::default(),
            changes: AtomicU16::new(0),
            #[cfg(test)]
            before_registration: Mutex::default(),
        });
        let (wake, receive) = mpsc::sync_channel(1);
        let worker = Arc::clone(&signals);
        let notify_ui = wake.clone();
        std::thread::Builder::new()
            .name("project-watch".into())
            .spawn(move || {
                let events = Arc::clone(&worker);
                let wakes = notify_ui.clone();
                let mut watcher = notify::recommended_watcher(move |event| {
                    let paths = events
                        .paths
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let backing = events
                        .backing
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let flags = paths.changed(&event, provider.as_deref(), &backing);
                    if flags != 0 {
                        let mut invalidated = events
                            .invalidated
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if flags & REWATCH != 0 {
                            invalidated.record(&event);
                        }
                        events.changes.fetch_or(flags, Ordering::AcqRel);
                        let _ = wakes.try_send(());
                    }
                })
                .ok();
                let mut paths = worker.paths();
                let mut directories = Directories::default();
                let mut complete =
                    worker.register(&paths, &mut stamps, &mut directories, watcher.as_mut());
                let mut watch_failed = false;
                let mut next_poll = Instant::now() + POLL_INTERVAL;
                while worker.changes.load(Ordering::Acquire) & STOPPED == 0 {
                    // A canonical path alone cannot prove that intermediate
                    // links are watched. Sample linked inputs even with a complete walk.
                    let polling =
                        !complete || stamps.iter().any(|(path, stamp)| *path != stamp.backing);
                    if polling && Instant::now() >= next_poll {
                        let flags = paths.poll(&mut stamps);
                        if !complete || flags & ANALYSIS != 0 {
                            worker.changes.fetch_or(flags | REWATCH, Ordering::AcqRel);
                        }
                        next_poll = Instant::now() + POLL_INTERVAL;
                    }
                    let flags = worker.changes.load(Ordering::Acquire);
                    if flags == 0 || flags & DISPATCHED != 0 {
                        if polling && flags == 0 {
                            let _ = receive
                                .recv_timeout(next_poll.saturating_duration_since(Instant::now()));
                        } else if receive.recv().is_err() {
                            return;
                        }
                        continue;
                    }
                    // A fixed window bounds work even when writes never stop.
                    let until = Instant::now() + DEBOUNCE;
                    while Instant::now() < until
                        && worker.changes.load(Ordering::Acquire) & STOPPED == 0
                    {
                        if receive
                            .recv_timeout(until.saturating_duration_since(Instant::now()))
                            .is_err()
                        {
                            break;
                        }
                    }
                    let (flags, invalidated) = {
                        let mut invalidated = worker
                            .invalidated
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let flags = worker
                            .changes
                            .fetch_and(!(REWATCH | WATCH_FAILED), Ordering::AcqRel);
                        (flags, std::mem::take(&mut *invalidated))
                    };
                    if flags & STOPPED != 0 {
                        return;
                    }
                    if let Some(watcher) = &mut watcher
                        && !matches!(invalidated, Invalidations::None)
                    {
                        directories.invalidate(&invalidated, watcher);
                    }
                    let next = worker.paths();
                    let inputs_changed = next != paths;
                    paths = next;
                    let mut rewatch = inputs_changed || flags & REWATCH != 0;
                    if !rewatch && flags & ANALYSIS != 0 {
                        let current = paths.input_stamps();
                        rewatch = current.iter().any(|(path, stamp)| {
                            stamps
                                .get(path)
                                .is_none_or(|before| before.backing != stamp.backing)
                        });
                        if !rewatch {
                            stamps = current;
                        }
                    }
                    if rewatch {
                        complete = worker.register(
                            &paths,
                            &mut stamps,
                            &mut directories,
                            watcher.as_mut(),
                        );
                    }
                    if flags & WATCH_FAILED != 0 {
                        let poll = paths.poll(&mut stamps);
                        let analysis = if watch_failed { 0 } else { ANALYSIS };
                        worker.changes.fetch_or(poll | analysis, Ordering::AcqRel);
                        watch_failed = true;
                    }
                    complete &= !watch_failed;
                    if worker.changes.load(Ordering::Acquire) & WORK != 0 {
                        worker.changes.fetch_or(DISPATCHED, Ordering::AcqRel);
                        let signals = Arc::clone(&worker);
                        let ack = notify_ui.clone();
                        // Flags stay set until the UI consumes them, so writes
                        // arriving behind this inbox entry join the same batch.
                        if inbox
                            .post_blocking(Box::new(move |cx| {
                                if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                                    workspace.start_refresh(id, &signals, cx);
                                }
                                signals.changes.fetch_and(!DISPATCHED, Ordering::AcqRel);
                                let _ = ack.try_send(());
                            }))
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            })?;
        Ok(Self { signals, wake })
    }

    fn request(&self, flags: u16) {
        self.signals.changes.fetch_or(flags, Ordering::AcqRel);
        let _ = self.wake.try_send(());
    }

    fn follow(&self, paths: WatchPaths) {
        let mut watched = self
            .signals
            .paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *watched != paths {
            *watched = paths;
            self.request(TREE | DISCOVER | REWATCH);
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.request(STOPPED);
    }
}

const DISPATCHED: u16 = 32;
const STOPPED: u16 = 64;
const WATCH_FAILED: u16 = 128;
const WORK: u16 = FULL | MANUAL | CARGO_INPUTS;

/// Refresh work belongs to a session. Closing the session cancels its Cargo command.
#[derive(Default)]
pub(super) struct Refresh {
    watch: Option<Watch>,
    running: Option<Cancellation>,
    reload_pending: bool,
    published: u64,
    pub(super) cargo_sources: BTreeMap<PathBuf, PendingCargoSource>,
    /// Targeted ownership answers for documents still open in the editor.
    pub(super) cargo_documents: BTreeMap<PathBuf, CargoDocument>,
    pub(super) cargo_inputs_error: Option<String>,
    /// Generated packages awaiting a fresh provider model.
    created: Vec<PathBuf>,
    pub(super) error: Option<String>,
}

impl Refresh {
    pub(super) fn has_current_cargo_document(&self, path: &Path) -> bool {
        self.cargo_documents
            .get(path)
            .is_some_and(|document| document.published == self.published)
    }

    /// Reports generated packages whose reload cannot finish.
    pub(super) fn report_unfinished_creations(
        &mut self,
        reason: &str,
        cx: &mut CommandContext<'_>,
    ) {
        for directory in self.created.drain(..) {
            report_creation_reload_failure(&directory, reason, cx);
        }
    }
}

impl Drop for Refresh {
    fn drop(&mut self) {
        if let Some(running) = &self.running {
            running.cancel();
        }
    }
}

/// Validated provider data. Publication keeps the original session and its tasks.
pub(super) struct Model {
    project: Project,
    paths: discovery::ProjectPaths,
    facts: serde_json::Value,
}

impl Model {
    pub(super) fn read(
        original: &Project,
        provider: &dyn ProjectProvider,
        cancellation: &Cancellation,
    ) -> Result<Self, String> {
        let (mut project, paths) =
            discovery::discover_project(provider, &original.root, cancellation)?;
        project.name.clone_from(&original.name);
        let facts = discovery::configuration_facts(provider, &project, cancellation)?;
        Ok(Self {
            project,
            paths,
            facts,
        })
    }

    pub(super) fn project(&self) -> &Project {
        &self.project
    }
}

struct Reconciled {
    revision: u64,
    published: u64,
    nav_revision: u64,
    model: Result<Option<Model>, String>,
    fallback_facts: Option<serde_json::Value>,
    navigation: navigation::Navigation,
    navigation_warning: Option<String>,
}

pub(super) fn navigation(
    project: &Project,
    provider: Option<&dyn ProjectProvider>,
    directories: &BTreeSet<String>,
    allow_missing_configuration: bool,
) -> Result<navigation::Navigation, String> {
    let config = match config::ProjectConfig::read_optional_text(&project.root)? {
        Some(text) => config::ProjectConfig::parse(&text)?,
        None if allow_missing_configuration => {
            config::ProjectConfig::new(project.name.clone(), project.provider.clone(), Vec::new())
        }
        None => return Err(config::LOST_CONFIGURATION.into()),
    };
    let suggested = provider.map_or_else(
        || config::conventional_roots(project),
        |provider| provider.logical_roots(project),
    );
    let mut navigation = navigation::Navigation::new(project, &config, suggested);
    navigation.reread(&project.root, directories);
    Ok(navigation)
}

impl State {
    pub(super) fn session_mut(&mut self, id: u64) -> Option<&mut Session> {
        if self.active.id == id {
            Some(&mut self.active)
        } else {
            self.others.get_mut(&id)
        }
    }
}

impl Session {
    pub(super) fn publish_model(&mut self, mut model: Model, cx: &mut CommandContext<'_>) -> bool {
        let current = self.current.as_mut().expect("open project");
        // Reopening can change the session's name while provider discovery runs.
        model.project.name.clone_from(&current.project.name);
        let changed = *current.project != model.project;
        if changed {
            for unit in &current.project.units {
                if let Some(next) = model.project.unit(&unit.id) {
                    for target in &unit.targets {
                        if !next
                            .targets
                            .iter()
                            .any(|candidate| candidate.id == target.id)
                        {
                            cx.shell.output().append(
                                format!(
                                    "Removed target {} ({}) from {}",
                                    target.name,
                                    target.kind.label(),
                                    unit.name
                                ),
                                Tone::Warning,
                            );
                        }
                    }
                } else {
                    cx.shell
                        .output()
                        .append(format!("Removed package {}", unit.name), Tone::Warning);
                }
            }
            for run in &self.configured.set.runs {
                if run.missing_target(&current.project).is_none()
                    && let Some(reason) = run.missing_target(&model.project)
                {
                    let message = configured::kept(&reason);
                    cx.shell.output().append(message, Tone::Warning);
                }
            }
            if current.project.workspace != model.project.workspace {
                self.collapsed.retain(|id| !packages::starts_collapsed(id));
                self.dependency_page = None;
                if self
                    .selected
                    .as_deref()
                    .and_then(|id| id.split_once('/'))
                    .is_some_and(|(_, local)| packages::starts_collapsed(local))
                {
                    self.selected = Some(format!("p{}/project", self.id));
                    self.scope = Scope::Project;
                }
            }
            current.project = Arc::new(model.project);
        }
        self.refresh.published += 1;
        for document in cx.shell.documents() {
            if let Some(path) = document.backing_file()
                && self.paths.manifests.get(path).is_some_and(|old| {
                    !path.starts_with(&current.project.root)
                        && model.paths.manifests.get(path) != Some(old)
                })
                && let Some(editor) = document.provider.session()
            {
                self.former_manifest_tabs
                    .insert(document.id, (path.to_owned(), editor.revision()));
            }
        }
        self.paths = model.paths;
        self.changed_manifest_links.clear();
        self.discovered_revision = self.manifest_revision;
        let facts_changed = self.configured.facts != model.facts;
        self.configured.facts = model.facts;
        self.refresh.error = None;
        let project = &current.project;
        if let Some(watch) = &self.refresh.watch {
            watch.follow(WatchPaths::new(
                project,
                &self.paths,
                current.provider.as_deref(),
                &self.configured.facts,
            ));
        }
        changed || facts_changed
    }

    /// Shows a tree that was read after the last change. The rows of what moved
    /// stay as they were: selected and open. If a closed folder hides the selected
    /// one, that folder is selected.
    pub(super) fn show_tree(&mut self, navigation: navigation::Navigation) {
        self.navigation.replace(navigation);
        let project = Arc::clone(&self.current.as_ref().expect("open project").project);
        for (source, destination) in std::mem::take(&mut self.moved) {
            let new_id = |id: &str| navigation::moved_id(id, &project.root, &source, &destination);
            self.collapsed = (std::mem::take(&mut self.collapsed).into_iter())
                .map(|id| new_id(&id).unwrap_or(id))
                .collect();
            let row = self.selected.as_deref().and_then(|row| row.split_once('/'));
            let Some(id) = row.and_then(|(_, id)| new_id(id)) else {
                continue;
            };
            let is_disk = navigation::is_disk_id(&id);
            let path = navigation::file_id_path(&id).unwrap_or_default();
            let local = (path.ancestors())
                .map(|path| match is_disk {
                    true => navigation::disk_id(path),
                    false => navigation::file_id(path),
                })
                .find(|id| self.navigation.contains(id));
            let local = local.as_deref().unwrap_or(PROJECT_NODE);
            self.selected = Some(format!("p{}/{local}", self.id));
        }
    }

    /// Keeps the state of the rows of modules, and of those below them, that get
    /// other ids.
    fn follow_modules(&mut self, moved: &[(String, String)]) {
        let new_id = |id: &str| {
            moved.iter().find_map(|(old, new)| {
                let below = id.strip_prefix(old.as_str())?;
                (below.is_empty() || below.starts_with('/')).then(|| format!("{new}{below}"))
            })
        };
        self.collapsed = (std::mem::take(&mut self.collapsed).into_iter())
            .map(|id| new_id(&id).unwrap_or(id))
            .collect();
        let row = self.selected.as_deref().and_then(|row| row.split_once('/'));
        if let Some(id) = row.and_then(|(_, id)| new_id(id)) {
            self.selected = Some(format!("p{}/{id}", self.id));
        }
    }

    /// Whether a file operation has the file or folder of the selected row now.
    fn is_selection_busy(&self, shell: &Shell) -> bool {
        let project = &self.current.as_ref().expect("open project").project;
        let row = self.selected.as_deref().and_then(|row| row.split_once('/'));
        let path = row.and_then(|(_, id)| navigation::file_id_path(id));
        path.is_some_and(|path| {
            let path = project.root.join(path);
            path.ancestors().any(|path| shell.file_reserved(path, None))
        })
    }

    pub(super) fn reconcile_selection(&mut self, cx: &mut CommandContext<'_>) {
        // It can be on its way to another path, of which the notice comes later.
        if self.is_selection_busy(cx.shell) {
            return;
        }
        let project = &self.current.as_ref().expect("open project").project;
        let exists = match &self.scope {
            Scope::Project => self
                .selected
                .as_deref()
                .and_then(|id| id.split_once('/'))
                .is_none_or(|(_, id)| {
                    id == PROJECT_NODE || id == "targets" || self.navigation.contains(id)
                }),
            scope => project.contains_scope(scope),
        };
        if !exists {
            self.scope = Scope::Project;
            self.selected = Some(format!("p{}/project", self.id));
            cx.shell
                .output()
                .append("The selected project item was removed", Tone::Warning);
        }
    }

    pub(super) fn request_refresh(&self) {
        if let Some(watch) = &self.refresh.watch {
            watch.request(FULL);
        }
    }
}

impl ProjectWorkspace {
    /// Reloads the original workspace and reports whether Cargo included the new package.
    pub fn refresh_after_creation(
        &self,
        root: &Path,
        directory: PathBuf,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        let id = std::iter::once(&state.active)
            .chain(state.others.values())
            .find(|session| {
                session
                    .current
                    .as_ref()
                    .is_some_and(|current| current.project.root == root)
            })
            .map(|session| session.id);
        let Some(session) = id.and_then(|id| state.session_mut(id)) else {
            report_creation_reload_failure(&directory, "the workspace is no longer open", cx);
            return;
        };
        session.refresh.created.push(directory);
        // A read already in flight may predate Cargo's manifest and files.
        session.manifest_revision += 1;
        let id = session.id;
        drop(state);
        let _ = self.reload_project(Some(id), cx);
    }

    /// Reads the trees again that had what moved, or have it now. The next ones
    /// show it as it was shown before.
    pub(super) fn follow_moved(
        &self,
        source: &Path,
        destination: &Path,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        let State { active, others, .. } = &mut *state;
        let mut changed = Vec::new();
        for session in std::iter::once(active).chain(others.values_mut()) {
            let Some(current) = &session.current else {
                continue;
            };
            let root = &current.project.root;
            if source.starts_with(root) || destination.starts_with(root) {
                session.navigation.moved(root, source, destination);
                (session.moved).push((source.to_owned(), destination.to_owned()));
                changed.push(session.id);
            }
            let modules = self.moved_modules(&current.project, source, destination);
            session.follow_modules(&modules);
        }
        drop(state);
        for id in changed {
            self.files_changed(id, cx);
        }
    }

    /// Reads the folders of the project `id` again after they were changed
    /// from here.
    pub(super) fn files_changed(&self, id: u64, cx: &mut CommandContext<'_>) {
        {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.session_mut(id) else {
                return;
            };
            // A read that is under way may still have the old files.
            session.navigation.revision += 1;
            if let Some(watch) = &session.refresh.watch {
                watch.request(TREE);
                return;
            }
        }
        self.run_refresh(id, TREE, cx);
    }

    pub(super) fn watch_project(
        &self,
        id: u64,
        initial: InitialWatch,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        let session = state.session_mut(id).expect("new project");
        match Watch::start(session, initial, cx.services.inbox()) {
            Ok(watch) => session.refresh.watch = Some(watch),
            Err(error) => cx.shell.output().append(
                format!("Cannot start monitoring project changes: {error}"),
                Tone::Warning,
            ),
        }
    }

    pub(super) fn reload_project(
        &self,
        id: Option<u64>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (id, signals) = {
            let mut state = self.state.borrow_mut();
            let id = id.unwrap_or(state.active.id);
            let session = state
                .session_mut(id)
                .filter(|session| session.current.is_some())
                .ok_or_else(|| CommandError::failed("no project is open"))?;
            if session.refresh.watch.is_none() && session.refresh.running.is_some() {
                session.refresh.reload_pending = true;
                return Ok(());
            }
            let signals = session.refresh.watch.as_ref().map(|watch| {
                // The watch starts what has to wait for another refresh.
                watch.request(FULL | MANUAL);
                Arc::clone(&watch.signals)
            });
            (id, signals)
        };
        match signals {
            Some(signals) => self.start_refresh(id, &signals, cx),
            None => self.run_refresh(id, FULL | MANUAL, cx),
        }
        Ok(())
    }

    fn start_refresh(&self, id: u64, signals: &WatchSignals, cx: &mut CommandContext<'_>) {
        let ready = {
            let state = self.state.borrow();
            let session = if state.active.id == id {
                Some(&state.active)
            } else {
                state.others.get(&id)
            };
            session.is_some_and(|session| session.refresh.running.is_none())
                && (state.active.id != id || self.preparing.borrow().is_none())
        };
        if ready {
            let work = if signals.changes.load(Ordering::Acquire) & CARGO_INPUTS != 0 {
                CARGO_INPUTS
            } else {
                WORK & !CARGO_INPUTS
            };
            let flags = signals.changes.fetch_and(!work, Ordering::AcqRel) & work;
            if flags != 0 {
                self.run_refresh(id, flags, cx);
            }
        }
    }

    /// Resolves paths skipped by the bounded walk on the project's refresh worker.
    pub(super) fn request_cargo_sources(&self, id: u64, cx: &mut CommandContext<'_>) {
        {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.session_mut(id) else {
                return;
            };
            if session.refresh.cargo_sources.is_empty() {
                return;
            }
            if let Some(watch) = &session.refresh.watch {
                watch.request(CARGO_INPUTS);
                return;
            }
        }
        self.run_refresh(id, CARGO_INPUTS, cx);
    }

    fn run_refresh(&self, id: u64, flags: u16, cx: &mut CommandContext<'_>) {
        let cancellation = Cancellation::default();
        let (
            project,
            provider,
            logical_roots,
            directories,
            nav_revision,
            revision,
            published,
            previous_facts,
            allow_missing_configuration,
            cargo_sources,
        ) = {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.session_mut(id) else {
                return;
            };
            let Some(current) = &session.current else {
                return;
            };
            if session.refresh.running.is_some() {
                return;
            }
            session.refresh.running = Some(cancellation.clone());
            let cargo_sources = (flags == CARGO_INPUTS).then(|| {
                let paths = session
                    .refresh
                    .cargo_sources
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                let directories = paths
                    .iter()
                    .flat_map(|path| session.unscanned_cargo_parents(path))
                    .map(Path::to_owned)
                    .collect::<BTreeSet<_>>();
                (paths, directories)
            });
            (
                current.project.clone(),
                current.provider.clone(),
                Arc::clone(&session.navigation.logical_roots),
                session.navigation.read_directories(),
                session.navigation.revision,
                session.manifest_revision,
                session.refresh.published,
                session.configured.facts.clone(),
                session.configured.text.is_none(),
                cargo_sources,
            )
        };
        if flags & MANUAL != 0 {
            cx.shell
                .trace_mut()
                .record("project.reload_started", id.to_string());
            cx.shell.set_status("Reloading project…");
        }
        let inbox = cx.services.inbox();
        let spawned = std::thread::Builder::new()
            .name("project-refresh".into())
            .spawn(move || {
                if let Some((paths, directories)) = cargo_sources {
                    let boundaries = read_cargo_boundaries(directories, &cancellation);
                    if !cancellation.is_cancelled() {
                        let _ = inbox.post_blocking(Box::new(move |cx| {
                            if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                                workspace
                                    .finish_cargo_sources(id, published, paths, boundaries, cx);
                            }
                        }));
                    }
                    return;
                }
                let model = provider
                    .as_ref()
                    .filter(|_| flags & DISCOVER != 0)
                    .map(|provider| Model::read(&project, provider.as_ref(), &cancellation))
                    .transpose();
                let fallback_facts = if model.is_err() {
                    provider.as_ref().and_then(|provider| {
                        discovery::refresh_configuration_facts(
                            provider.as_ref(),
                            &project,
                            &previous_facts,
                            &cancellation,
                        )
                        .ok()
                    })
                } else {
                    None
                };
                if cancellation.is_cancelled() {
                    return;
                }
                let next = model
                    .as_ref()
                    .ok()
                    .and_then(Option::as_ref)
                    .map_or(project.as_ref(), Model::project);
                let (navigation, navigation_warning) = match navigation(
                    next,
                    provider.as_deref(),
                    &directories,
                    allow_missing_configuration,
                ) {
                    Ok(tree) => (tree, None),
                    Err(reason) => {
                        let mut tree =
                            navigation::Navigation::from_roots(&next.root, logical_roots);
                        tree.reread(&next.root, &directories);
                        (tree, Some(reason))
                    }
                };
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                        workspace.finish_project_refresh(
                            id,
                            flags,
                            Reconciled {
                                revision,
                                published,
                                nav_revision,
                                model,
                                fallback_facts,
                                navigation,
                                navigation_warning,
                            },
                            cx,
                        );
                    }
                }));
            });
        if let Err(error) = spawned {
            self.refresh_start_failed(id, flags, error, cx);
        }
    }

    fn refresh_start_failed(
        &self,
        id: u64,
        flags: u16,
        error: std::io::Error,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        let Some(session) = state.session_mut(id) else {
            return;
        };
        session.refresh.running = None;
        if flags == CARGO_INPUTS {
            let reason = format!("Cannot resolve saved Cargo inputs: {error}");
            if session.refresh.cargo_inputs_error.as_ref() != Some(&reason) {
                cx.shell.output().append(&reason, Tone::Warning);
            }
            session.refresh.cargo_inputs_error = Some(reason);
        } else {
            let reason = format!("Cannot start project reload: {error}");
            session.refresh.report_unfinished_creations(&reason, cx);
            report_failure(session, reason, cx);
        }
    }

    fn finish_cargo_sources(
        &self,
        id: u64,
        published: u64,
        paths: Vec<PathBuf>,
        boundaries: CargoBoundaries,
        cx: &mut CommandContext<'_>,
    ) {
        let (resolution, reload) = {
            let mut state = self.state.borrow_mut();
            let Some(session) = state.session_mut(id) else {
                return;
            };
            session.refresh.running = None;
            if session.refresh.published != published {
                // The launch path can publish a new package model during the probe.
                drop(state);
                self.request_cargo_sources(id, cx);
                return;
            }
            let mut saved = 0;
            let mut resolved_save = false;
            for path in paths {
                let Some(change) = session.refresh.cargo_sources.remove(&path) else {
                    continue;
                };
                let Some(owned) = session.cargo_input_owner(&path, &boundaries) else {
                    session.refresh.cargo_sources.insert(path, change);
                    continue;
                };
                resolved_save |= change.save_revision != 0;
                if cx.shell.documents().iter().any(|tab| {
                    tab.backing_file() == Some(path.as_path())
                        || tab.opened_paths().any(|alias| alias == path)
                }) {
                    session
                        .refresh
                        .cargo_documents
                        .insert(path, CargoDocument { owned, published });
                }
                if owned {
                    session.verification.changed_source_revision = session
                        .verification
                        .changed_source_revision
                        .max(change.revision);
                    saved = saved.max(change.save_revision);
                }
            }
            session.refresh.cargo_inputs_error = None;
            let resolution = resolved_save.then(|| {
                (
                    Arc::clone(&session.current.as_ref().expect("open project").project),
                    (saved != 0).then_some(saved),
                )
            });
            (
                resolution,
                std::mem::take(&mut session.refresh.reload_pending),
            )
        };
        if let Some((project, revision)) = resolution {
            cx.shell.trace_mut().record(
                "project.cargo_save_resolved",
                project.root.display().to_string(),
            );
            self.cargo_save_resolved(project, revision, cx);
        }
        if reload {
            self.run_refresh(id, FULL | MANUAL, cx);
        } else {
            self.request_cargo_sources(id, cx);
        }
    }

    fn finish_project_refresh(
        &self,
        id: u64,
        flags: u16,
        result: Reconciled,
        cx: &mut CommandContext<'_>,
    ) {
        let (previous, project, analysis, retry_tree) = {
            let mut state = self.state.borrow_mut();
            let active = state.active.id == id;
            let Some(session) = state.session_mut(id) else {
                return;
            };
            session.refresh.running = None;
            if std::mem::take(&mut session.refresh.reload_pending) {
                drop(state);
                self.run_refresh(id, FULL | MANUAL, cx);
                return;
            }
            if session.manifest_revision != result.revision
                || session.refresh.published != result.published
                || active && self.preparing.borrow().is_some()
            {
                if let Some(watch) = &session.refresh.watch {
                    watch.request(flags);
                } else if !session.refresh.created.is_empty() {
                    drop(state);
                    self.run_refresh(id, FULL | MANUAL, cx);
                } else {
                    drop(state);
                    self.request_cargo_sources(id, cx);
                }
                return;
            }
            let previous = session
                .current
                .as_ref()
                .expect("open project")
                .project
                .clone();
            let was_unhealthy = session.refresh.error.is_some();
            let mut analysis = false;
            let fresh_tree = session.navigation.revision == result.nav_revision;
            let navigation_warning = result.navigation_warning;
            if fresh_tree {
                session.show_tree(result.navigation);
                if let Some(error) = &navigation_warning {
                    let report = config::unusable(&previous.root, error);
                    cx.shell.output().append(&report, Tone::Warning);
                }
            } else if let Some(watch) = &session.refresh.watch {
                watch.request(TREE);
            }
            match result.model {
                Ok(Some(model)) => {
                    analysis =
                        session.publish_model(model, cx) || was_unhealthy || flags & ANALYSIS != 0;
                }
                Ok(None) => {}
                Err(reason) => {
                    if let Some(facts) = result.fallback_facts
                        && facts != session.configured.facts
                    {
                        session.configured.facts = facts;
                        let current = session.current.as_ref().expect("open project");
                        if let Some(watch) = &session.refresh.watch {
                            watch.follow(WatchPaths::new(
                                &current.project,
                                &session.paths,
                                current.provider.as_deref(),
                                &session.configured.facts,
                            ));
                        }
                        analysis = true;
                    }
                    report_failure(session, reason, cx);
                }
            }
            session.reconcile_selection(cx);
            let project = &session.current.as_ref().expect("open project").project;
            if session.refresh.error.is_none() {
                cx.shell
                    .trace_mut()
                    .record("project.refreshed", &project.name);
                if active && (was_unhealthy || flags & MANUAL != 0) {
                    cx.shell.set_status(format!("Reloaded {}", project.name));
                }
            } else if active && flags & MANUAL != 0 {
                let failure = format!("Reload failed for {} · Project Health", project.name);
                (cx.shell).set_failure(failure, ViewId::literal(VIEW_HEALTH));
            }
            if flags & DISCOVER != 0 {
                for directory in std::mem::take(&mut session.refresh.created) {
                    if let Some(reason) = session
                        .refresh
                        .error
                        .as_ref()
                        .or(navigation_warning.as_ref())
                    {
                        report_creation_reload_failure(&directory, reason, cx);
                    } else {
                        let member = project
                            .units
                            .iter()
                            .any(|unit| unit.manifest.parent() == Some(&directory));
                        let message = if member {
                            format!("Created workspace member {}", directory.display())
                        } else {
                            format!(
                                "Cargo did not include the new package in this workspace. Created {}.",
                                directory.display()
                            )
                        };
                        cx.shell
                            .trace_mut()
                            .record("project.creation_reloaded", &message);
                        cx.shell
                            .output()
                            .append(&message, if member { Tone::Normal } else { Tone::Warning });
                        cx.shell.set_status(message);
                    }
                }
            }
            let retry_tree = !fresh_tree && session.refresh.watch.is_none();
            (previous, project.clone(), analysis, retry_tree)
        };
        if retry_tree {
            self.run_refresh(id, TREE, cx);
        }
        if analysis {
            self.update_dependency_workspaces(cx);
            self.project_refreshed(&previous, &project, cx);
        }
        self.request_cargo_sources(id, cx);
    }

    /// Observes successful discovery that may change workspace analysis.
    pub fn observe_refresh(
        &self,
        cx: &mut ActivationContext<'_>,
        observer: RefreshObserver,
    ) -> Result<(), ActivationError> {
        self.refresh_observers
            .register(cx, &format!("refresh:{}", cx.module()), observer)
    }

    pub(super) fn project_refreshed(
        &self,
        previous: &Project,
        project: &Project,
        cx: &mut CommandContext<'_>,
    ) {
        let members = previous
            .units
            .iter()
            .chain(&project.units)
            .filter_map(|unit| unit.manifest.parent().map(Path::to_owned))
            .collect();
        for observer in self.refresh_observers.values() {
            observer(&project.root, &members, cx);
        }
    }
}

fn report_creation_reload_failure(directory: &Path, reason: &str, cx: &mut CommandContext<'_>) {
    let message = format!(
        "Created {}, but reload did not finish: {reason}. Open the workspace if needed and use Project > Reload Project.",
        directory.display()
    );
    cx.shell
        .trace_mut()
        .record("project.creation_refresh_failed", &message);
    cx.shell.report_failure(message);
}

pub(super) fn report_failure(session: &mut Session, reason: String, cx: &mut CommandContext<'_>) {
    let reason: String = reason.chars().take(1024).collect();
    if session.refresh.error.as_ref() != Some(&reason) {
        let name = &session.current.as_ref().expect("open project").project.name;
        let message = format!("Cannot reload {name}: {reason}");
        cx.shell
            .trace_mut()
            .record("project.refresh_failed", &message);
        cx.shell.output().append(&message, Tone::Error);
    }
    session.refresh.error = Some(reason);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WorkspaceDetails;
    use notify::event::{Flag, ModifyKind, RenameMode};
    use retrowork_platform::Platform;

    #[test]
    fn a_refresh_started_before_reopening_keeps_the_sessions_new_name() {
        let mut platform = Platform::builder().build();
        platform
            .services()
            .inbox()
            .try_post(Box::new(|cx| {
                let original = Project {
                    root: PathBuf::from("/workspace"),
                    name: "workspace".into(),
                    provider: "cargo".into(),
                    units: Vec::new(),
                    workspace: None,
                };
                let model = Model {
                    project: Project {
                        workspace: Some(WorkspaceDetails::default()),
                        ..original.clone()
                    },
                    paths: discovery::ProjectPaths::default(),
                    facts: serde_json::Value::Null,
                };
                let mut session = Session {
                    current: Some(ProjectSession {
                        project: Arc::new(Project {
                            name: "Team Workspace".into(),
                            ..original
                        }),
                        provider: None,
                    }),
                    ..Session::default()
                };

                assert!(session.publish_model(model, cx));
                let current = session.current.unwrap();
                assert_eq!(current.project.name, "Team Workspace");
                assert!(current.project.workspace.is_some());
            }))
            .unwrap();
        assert_eq!(platform.pump(), 1);
    }

    struct CargoSourceTest(PathBuf);

    impl Module for CargoSourceTest {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.cargo-sources",
                "Cargo Sources Test",
                Version::new(1, 0, 0),
            )
            .depends_on(Dependency::literal(MODULE_ID, "^0.1"))
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let workspace = cx.require_service::<ProjectWorkspace>()?;
            let root = self.0.clone();
            {
                let mut state = workspace.state.borrow_mut();
                state.active.current = Some(ProjectSession {
                    project: Arc::new(Project {
                        workspace: None,
                        provider: "cargo".into(),
                        name: "sample".into(),
                        root: root.clone(),
                        units: Vec::new(),
                    }),
                    provider: None,
                });
                // Keep the ownership worker queued until the test releases it.
                state.active.refresh.running = Some(Cancellation::default());
            }
            workspace.observe_cargo_saves(
                cx,
                Rc::new(|_, revision, cx| {
                    if let Some(revision) = revision {
                        cx.shell
                            .trace_mut()
                            .record("test.owned-cargo-save", revision.to_string());
                    }
                }),
            )?;
            let projects = Rc::clone(&workspace);
            cx.command(
                CommandId::literal("test.complete-cargo-check"),
                "Complete Cargo Check",
                move |cx| {
                    let run = projects
                        .begin_save_check(&root, "cargo check", None)
                        .unwrap();
                    let outcome = if cx.args == Some(&serde_json::json!("cancel")) {
                        VerificationOutcome::Cancelled
                    } else {
                        VerificationOutcome::Passed
                    };
                    assert!(projects.finish_verification(
                        run,
                        outcome,
                        [],
                        CompilerInputs::default()
                    ));
                    Ok(())
                },
            )?;
            let projects = Rc::clone(&workspace);
            cx.command(
                CommandId::literal("test.release-cargo-probe"),
                "Release Cargo Probe",
                move |cx| {
                    let id = {
                        let mut state = projects.state.borrow_mut();
                        state.active.refresh.running = None;
                        state.active.id
                    };
                    projects.request_cargo_sources(id, cx);
                    Ok(())
                },
            )?;
            cx.command(
                CommandId::literal("test.fail-cargo-probe"),
                "Fail Cargo Probe",
                move |cx| {
                    let id = workspace.state.borrow().active.id;
                    workspace.refresh_start_failed(
                        id,
                        CARGO_INPUTS,
                        std::io::Error::other("worker unavailable"),
                        cx,
                    );
                    Ok(())
                },
            )
        }
    }

    fn queue_cargo_save(root: &Path) -> Platform {
        let path = root.join("unscanned/source.rs");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, "// original\n").unwrap();
        let mut platform = Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(CargoSourceTest(root.to_owned()))
            .build();
        platform
            .execute(&CommandId::literal("test.complete-cargo-check"), None)
            .unwrap();
        fs::write(&path, "// changed\n").unwrap();
        platform.shell_mut().document_save_finished(path, true);
        platform.flush_requests().unwrap();
        assert!(cargo_test_status(&platform, "source ownership pending"));
        platform
    }

    fn cargo_test_status(platform: &Platform, text: &str) -> bool {
        platform
            .contributions()
            .status_items(platform.shell())
            .any(|label| label.starts_with("Cargo:") && label.contains(text))
    }

    fn wait_for_owned_save(platform: &mut Platform) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !platform
            .shell()
            .trace()
            .since(0)
            .iter()
            .any(|event| event.kind == "test.owned-cargo-save" && event.detail == "1")
        {
            assert!(
                Instant::now() < deadline,
                "the unresolved save was not delivered"
            );
            platform.wait(Duration::from_millis(20));
            platform.pump();
        }
    }

    #[test]
    fn a_check_started_after_a_queued_save_stays_current_when_ownership_resolves() {
        let root = tempfile::tempdir().unwrap();
        let mut platform = queue_cargo_save(root.path());
        platform
            .execute(&CommandId::literal("test.complete-cargo-check"), None)
            .unwrap();
        assert!(cargo_test_status(&platform, "source ownership pending"));
        platform
            .execute(&CommandId::literal("test.release-cargo-probe"), None)
            .unwrap();
        wait_for_owned_save(&mut platform);
        assert!(cargo_test_status(&platform, "Check passed"));
        assert!(!cargo_test_status(&platform, "source ownership pending"));
        assert!(!cargo_test_status(&platform, "saved sources changed"));
    }

    #[test]
    fn a_probe_start_failure_preserves_the_save_for_reload() {
        check_ownership_failure_recovery(false);
    }

    #[test]
    fn a_lookup_failure_after_a_cancelled_check_opens_its_reload_action() {
        check_ownership_failure_recovery(true);
    }

    fn check_ownership_failure_recovery(cancel_check: bool) {
        let root = tempfile::tempdir().unwrap();
        let mut platform = queue_cargo_save(root.path());
        if cancel_check {
            platform
                .execute(
                    &CommandId::literal("test.complete-cargo-check"),
                    Some(&serde_json::json!("cancel")),
                )
                .unwrap();
            assert!(cargo_test_status(&platform, "Check cancelled"));
        }
        platform
            .execute(&CommandId::literal("test.fail-cargo-probe"), None)
            .unwrap();
        assert!(cargo_test_status(
            &platform,
            "Cargo: Source ownership lookup failed"
        ));
        assert!(
            !platform
                .shell()
                .trace()
                .since(0)
                .iter()
                .any(|event| event.kind == "test.owned-cargo-save")
        );
        platform
            .execute(&CommandId::literal("projects.show-cargo-status"), None)
            .unwrap();
        assert_eq!(
            platform.shell().active_view(ViewLocation::Bottom),
            Some(&ViewId::literal(VIEW_HEALTH))
        );
        let health = ViewId::literal(VIEW_HEALTH);
        let Some(ViewContent::Tree(tree)) = platform.view_content(&health) else {
            panic!("expected Project Health");
        };
        let failure = tree
            .roots
            .iter()
            .find(|row| row.label.contains("worker unavailable"))
            .unwrap();
        let action = format!("{}/action", failure.id);
        assert!(
            tree.roots
                .iter()
                .any(|row| row.id == action && row.label.contains("Reload Project"))
        );
        platform
            .view_event(
                &retrowork_platform::ViewTarget::View(health),
                ViewEvent::TreeActivate(action),
            )
            .unwrap();
        wait_for_owned_save(&mut platform);
        assert!(!cargo_test_status(
            &platform,
            "Source ownership lookup failed"
        ));
        assert!(cargo_test_status(&platform, "saved sources changed"));
    }

    struct WatchTestProvider;

    impl ProjectProvider for WatchTestProvider {
        fn id(&self) -> &'static str {
            "watch-test"
        }

        fn name(&self) -> &'static str {
            "Watch Test"
        }

        fn actions(&self) -> &'static [ActionDefinition] {
            &[]
        }

        fn detect(&self, directory: &Path) -> bool {
            directory.join(".cargo/config.toml").is_file()
        }

        fn discovery_inputs(&self, project: &Project) -> Vec<PathBuf> {
            vec![project.root.join(".cargo/config.toml")]
        }

        fn configuration_facts(
            &self,
            project: &Project,
            _: &mut dyn FnMut(&task::ProcessSpec) -> Result<task::Captured, String>,
        ) -> Result<serde_json::Value, String> {
            let input = project.root.join("rustup-settings.toml");
            if !input.exists() {
                return Ok(serde_json::Value::Null);
            }
            let selection = fs::read_to_string(&input).unwrap();
            if selection == "before" {
                fs::write(&input, "after").unwrap();
            }
            Ok(serde_json::json!({"selection": selection, "input": input}))
        }

        fn configuration_inputs(&self, facts: &serde_json::Value) -> Vec<PathBuf> {
            facts["input"]
                .as_str()
                .map(PathBuf::from)
                .into_iter()
                .collect()
        }

        fn discovery(&self, directory: &Path) -> task::ProcessSpec {
            task::ProcessSpec::new("/bin/true", directory)
        }

        fn parse_discovery(&self, directory: &Path, _: &task::Captured) -> Result<Project, String> {
            Ok(Project {
                workspace: None,
                name: "Catch-up".into(),
                provider: self.id().into(),
                root: directory.to_owned(),
                units: Vec::new(),
            })
        }

        fn availability(&self, _: &Project, _: &ActionId, _: &Scope) -> Result<(), String> {
            Err("no actions".into())
        }

        fn plan(&self, _: &Project, _: &Request<'_>) -> Result<task::ProcessSpec, String> {
            Err("no actions".into())
        }

        fn interpret(&self, _: &Project, _: &task::OutputLine) -> Vec<Interpretation> {
            Vec::new()
        }
    }

    struct WatchTestModule;

    impl Module for WatchTestModule {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.watch", "Watch Test", Version::new(1, 0, 0))
                .depends_on(Dependency::literal(MODULE_ID, "^0.1"))
        }

        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.require_service::<ProjectRegistry>()?
                .register(cx, Arc::new(WatchTestProvider))?;
            cx.require_service::<ProjectWorkspace>()?.observe_refresh(
                cx,
                Rc::new(|root, _, cx| {
                    cx.shell
                        .trace_mut()
                        .record("test.workspace_refreshed", root.display().to_string());
                }),
            )
        }
    }

    #[test]
    fn stopping_boundary_discovery_ends_the_walk_before_visiting_children() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        fs::create_dir(root.join("child")).unwrap();
        let workspace = WatchPaths {
            roots: BTreeSet::from([root.clone()]),
            files: BTreeSet::new(),
            output: BTreeSet::new(),
        };
        let (directories, complete) =
            workspace.directories(2, &BTreeSet::new(), |_, _| ControlFlow::Break(()));
        assert_eq!(directories, BTreeSet::from([root]));
        assert!(!complete);
    }

    #[test]
    fn initial_watch_revalidates_facts_changed_before_the_first_stamp() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.join(".cargo")).unwrap();
        fs::write(root.join(".cargo/config.toml"), "").unwrap();
        fs::write(root.join("rustup-settings.toml"), "before").unwrap();
        config::ProjectConfig::new("Catch-up".into(), WatchTestProvider.id().into(), Vec::new())
            .create(&root)
            .unwrap();
        let mut platform = retrowork_platform::Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(WatchTestModule)
            .build();
        platform
            .execute(
                &CommandId::literal(COMMAND_OPEN),
                Some(&serde_json::json!({ "directory": root })),
            )
            .unwrap();
        let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while workspace.with_project_facts(&root, |facts| facts["selection"] == "after")
            != Some(true)
        {
            assert!(
                Instant::now() < deadline,
                "watch registration never refreshed the old selection"
            );
            platform.wait(Duration::from_millis(20));
            platform.pump();
        }
    }

    #[test]
    fn watch_reinstallation_catches_up_after_manual_reload() {
        use retrowork_platform::{Platform, ViewTarget};

        fn settle(platform: &mut Platform, what: &str, ready: impl Fn(&Platform) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ready(platform) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                platform.wait(Duration::from_millis(20));
                platform.pump();
            }
        }

        fn tree_lists(platform: &Platform, name: &str) -> bool {
            let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::literal(VIEW_TREE))
            else {
                return false;
            };
            tree.visible().iter().any(|(_, node)| node.label == name)
        }

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let src = root.join("src");
        let cargo = root.join(".cargo");
        let config = cargo.join("config.toml");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&cargo).unwrap();
        fs::write(&config, "[build]\nrustflags = []\n").unwrap();
        fs::write(src.join("original.rs"), "").unwrap();
        config::ProjectConfig::new("Catch-up".into(), WatchTestProvider.id().into(), Vec::new())
            .create(&root)
            .unwrap();
        let mut platform = Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .module(WatchTestModule)
            .build();
        platform
            .execute(
                &CommandId::literal(COMMAND_OPEN),
                Some(&serde_json::json!({ "directory": root })),
            )
            .unwrap();
        let recorded = |platform: &Platform, after, kind| {
            platform
                .shell()
                .trace()
                .since(after)
                .iter()
                .any(|event| event.kind == kind)
        };
        settle(&mut platform, "the initial watch and read", |platform| {
            recorded(platform, 0, "project.refreshed")
        });
        platform
            .view_event(
                &ViewTarget::View(ViewId::literal(VIEW_TREE)),
                ViewEvent::TreeToggle("p1/file:src".into()),
            )
            .unwrap();
        settle(&mut platform, "the expanded directory", |platform| {
            tree_lists(platform, "original.rs")
        });

        let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
        let original = workspace.project().unwrap();
        for (file, edit_config) in [("source-only.rs", false), ("new-config.rs", true)] {
            let (registration_started, started) = mpsc::channel();
            let (resume, paused) = mpsc::channel();
            let signals = {
                let state = workspace.state.borrow();
                let watch = state.active.refresh.watch.as_ref().unwrap();
                *watch.signals.before_registration.lock().unwrap() = Some(Box::new(move || {
                    registration_started.send(()).unwrap();
                    let _ = paused.recv_timeout(Duration::from_secs(15));
                }));
                *watch.signals.invalidated.lock().unwrap() =
                    Invalidations::Paths(BTreeSet::from([src.clone(), cargo.clone()]));
                watch.request(TREE | DISCOVER | REWATCH);
                Arc::clone(&watch.signals)
            };
            started.recv_timeout(Duration::from_secs(10)).unwrap();

            let mark = platform.shell().trace().last_seq();
            platform
                .execute(&CommandId::literal(COMMAND_RELOAD), None)
                .unwrap();
            settle(
                &mut platform,
                "manual reload to notify analysis",
                |platform| recorded(platform, mark, "test.workspace_refreshed"),
            );
            assert_eq!(signals.changes.load(Ordering::Acquire) & WORK, 0);
            let mark = platform.shell().trace().last_seq();
            if edit_config {
                fs::write(&config, "[build]\nrustflags = [\"--cfg\", \"gap\"]\n").unwrap();
            }
            fs::write(src.join(file), "").unwrap();
            assert!(!tree_lists(&platform, file));

            resume.send(()).unwrap();
            settle(&mut platform, "the post-registration read", |platform| {
                tree_lists(platform, file)
            });
            assert!(recorded(&platform, mark, "project.refreshed"));
            assert_eq!(
                recorded(&platform, mark, "test.workspace_refreshed"),
                edit_config
            );
            assert_eq!(workspace.project().unwrap(), original);
        }
    }

    #[test]
    fn watcher_classifies_input_replacements_renames_and_event_loss() {
        let root = PathBuf::from("/work");
        let lockfile = root.join("Cargo.lock");
        let paths = WatchPaths {
            roots: BTreeSet::from([root.clone()]),
            files: BTreeSet::from([lockfile.clone()]),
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
        std::os::unix::fs::symlink(first, &link).unwrap();
        let paths = WatchPaths {
            roots: BTreeSet::new(),
            files: BTreeSet::from([link.clone()]),
            output: BTreeSet::new(),
        };
        let mut stamps = paths.input_stamps();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(second, &link).unwrap();
        assert!(stamps[&link].file == paths.input_stamps()[&link].file);
        assert_eq!(paths.poll(&mut stamps), FULL | REWATCH);
        assert_eq!(paths.poll(&mut stamps), TREE | DISCOVER);
    }

    #[derive(Default)]
    struct RecordingWatcher {
        fail: PathBuf,
        added: Vec<PathBuf>,
        removed: Vec<PathBuf>,
        create_before_watch: Option<(PathBuf, PathBuf)>,
        backend: Option<notify::RecommendedWatcher>,
    }

    impl notify::Watcher for RecordingWatcher {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            Ok(Self::default())
        }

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

        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    #[test]
    fn child_created_before_parent_watch_sends_file_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let child = root.join("new");
        let paths = WatchPaths {
            roots: BTreeSet::from([root.clone()]),
            files: BTreeSet::new(),
            output: BTreeSet::new(),
        };
        let backing = BTreeSet::new();
        let (send, receive) = mpsc::channel();
        let observed = paths.clone();
        let backend = notify::recommended_watcher(move |event: notify::Result<Event>| {
            if let Ok(event) = event
                && matches!(event.kind, EventKind::Create(_))
            {
                let flags = observed.changed(&Ok(event.clone()), None, &BTreeSet::new());
                let _ = send.send((event.paths, flags));
            }
        })
        .unwrap();
        let mut watcher = RecordingWatcher {
            create_before_watch: Some((root.clone(), child.clone())),
            backend: Some(backend),
            ..Default::default()
        };
        let mut watches = Directories::default();
        assert!(watches.follow(&paths, &backing, &mut watcher));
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
        std::os::unix::fs::symlink(&external, root.join("link")).unwrap();
        fs::write(&config, "[build]\nincremental = true\n").unwrap();
        let paths = WatchPaths {
            roots: BTreeSet::from([root.clone(), external.clone()]),
            files: BTreeSet::from([config.clone()]),
            output: BTreeSet::from([root.join("target")]),
        };
        assert!(
            !paths
                .directories(1, &BTreeSet::new(), |_, _| ControlFlow::Continue(true))
                .1
        );
        let mut stamps = paths.input_stamps();
        let mut watcher = RecordingWatcher {
            fail: failed.clone(),
            ..Default::default()
        };
        let mut watches = Directories::default();
        assert!(!watches.follow(&paths, &BTreeSet::new(), &mut watcher));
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
        assert_eq!(paths.poll(&mut stamps), TREE | DISCOVER);
        let lost = paths.changed(
            &Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            None,
            &BTreeSet::new(),
        );
        assert_eq!(lost, FULL | REWATCH);
        assert!(!watches.follow(&paths, &BTreeSet::new(), &mut watcher));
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
        assert_eq!(paths.poll(&mut stamps), FULL | REWATCH);
        assert_eq!(paths.poll(&mut stamps), TREE | DISCOVER);
        let added = external.join("new");
        fs::create_dir(&added).unwrap();
        assert!(!watches.follow(&paths, &BTreeSet::new(), &mut watcher));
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
