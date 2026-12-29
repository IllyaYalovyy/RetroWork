//! Files kept in memory.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::SystemTime,
};

use notify::{
    Event, EventKind, RecursiveMode,
    event::{CreateKind, DataChange, MetadataKind, ModifyKind, RemoveKind, RenameMode},
};
use rustix::io::Errno;

use super::{
    Attributes, ChangeHandler, Entries, Entry, File, FileSystem, Handle, Identity, Kind, Metadata,
    Moment, Open, Watcher, not_regular,
};

/// The number of the top folder.
const ROOT: u64 = 0;
/// Links that one path may go through.
const MAX_LINKS: usize = 40;
/// Bits taken away from the permissions of every new entry.
const HIDDEN_BITS: u32 = 0o022;
/// The user and group that everything belongs to.
const USER: u32 = 1000;

const READ: u32 = 0o400;
const WRITE: u32 = 0o200;
const SEARCH: u32 = 0o100;

/// Files kept in memory, for tests and for places that have no disk.
///
/// They follow the rules of Linux for one user without special rights: links,
/// files with several names or none, permission bits and locks. Each change has a
/// later time than the one before. Watchers are told before a change returns.
#[derive(Clone)]
pub struct Memory {
    state: Arc<Mutex<State>>,
}

struct State {
    /// Told in the identities, so files of two memories never look the same.
    volume: u64,
    nodes: BTreeMap<u64, Node>,
    /// The nodes as they were synced. Their folders and names are the synced ones.
    synced: BTreeMap<u64, Node>,
    next_node: u64,
    last_change: Moment,
    watches: BTreeMap<u64, Watches>,
    next_watcher: u64,
}

/// A file, folder or link without its names.
#[derive(Clone)]
struct Node {
    contents: Contents,
    mode: u32,
    group: u32,
    attributes: Attributes,
    modified: Moment,
    changed: Moment,
    /// How many folders list it.
    names: u64,
    /// How many handles have it open.
    opened: u64,
    is_locked: bool,
}

#[derive(Clone)]
enum Contents {
    /// Shared with the synced file as long as it is the same.
    File(Arc<Vec<u8>>),
    Folder(BTreeMap<OsString, u64>),
    Link(PathBuf),
}

/// What one watcher follows.
struct Watches {
    handler: Arc<Mutex<ChangeHandler>>,
    paths: BTreeMap<PathBuf, (u64, RecursiveMode)>,
}

/// Where a path leads.
struct Place {
    /// The folder of the entry, and its name there. `None` for the top folder
    /// and for a path that ends in `..`, which give no name.
    entry: Option<(u64, OsString)>,
    /// `None` when only the entry itself is missing.
    node: Option<u64>,
    /// The path without links.
    path: PathBuf,
}

impl Place {
    fn existing(&self) -> io::Result<u64> {
        self.node.ok_or_else(|| Errno::NOENT.into())
    }

    /// The folder and name of an entry that can be made, moved or removed.
    fn entry(&self) -> io::Result<&(u64, OsString)> {
        self.entry.as_ref().ok_or_else(|| Errno::BUSY.into())
    }
}

/// Events to hand out once the files are no longer locked.
#[derive(Default)]
struct Deliveries(Vec<(Arc<Mutex<ChangeHandler>>, Event)>);

impl Deliveries {
    fn hand_out(self) {
        for (handler, event) in self.0 {
            handler.lock().unwrap_or_else(PoisonError::into_inner)(Ok(event));
        }
    }
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

impl Memory {
    /// An empty top folder.
    pub fn new() -> Self {
        static MEMORIES: AtomicU64 = AtomicU64::new(0);
        let mut state = State {
            volume: u64::MAX - MEMORIES.fetch_add(1, Ordering::Relaxed),
            nodes: BTreeMap::new(),
            synced: BTreeMap::new(),
            next_node: ROOT,
            last_change: Moment::default(),
            watches: BTreeMap::new(),
            next_watcher: 0,
        };
        let root = state.add(Contents::Folder(BTreeMap::new()), 0o755);
        state.node_mut(root).names = 1;
        state.synced.insert(root, state.node(root).clone());
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// The files as they are found after a crash right now. They are the same files,
    /// but nobody has them open, locked or watched.
    ///
    /// `survives` says what is left of the changes that nobody has synced: those of
    /// [files](Kind::File) are their contents, those of [folders](Kind::Folder) the
    /// names in them. All of it is when only a program ends.
    pub fn after_crash(&self, survives: impl Fn(Kind) -> bool) -> Self {
        let state = self.state();
        let mut nodes = BTreeMap::<u64, Node>::new();
        let mut left = vec![ROOT];
        while let Some(id) = left.pop() {
            if let Some(node) = nodes.get_mut(&id) {
                node.names += 1;
                continue;
            }
            let node = state.after_crash(id, &survives);
            if let Contents::Folder(entries) = &node.contents {
                left.extend(entries.values());
            }
            nodes.insert(id, node);
        }
        Self {
            state: Arc::new(Mutex::new(State {
                volume: state.volume,
                synced: nodes.clone(),
                nodes,
                next_node: state.next_node,
                last_change: state.last_change,
                watches: BTreeMap::new(),
                next_watcher: 0,
            })),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Makes a new entry of a folder.
    fn create(&self, path: &Path, contents: Contents, mode: u32) -> io::Result<()> {
        let mut state = self.state();
        let place = state.find(path, false)?;
        if place.node.is_some() {
            return Err(Errno::EXIST.into());
        }
        let deliveries = state.create(&place, contents, mode)?.1;
        drop(state);
        deliveries.hand_out();
        Ok(())
    }

    fn move_entry(&self, from: &Path, to: &Path, replace: bool) -> io::Result<()> {
        let mut state = self.state();
        let source = state.find(from, false)?;
        let target = state.find(to, false)?;
        let (old_folder, old_name) = source.entry()?.clone();
        if !replace && (target.node.is_some() && source.node.is_some() || target.entry.is_none()) {
            return Err(Errno::EXIST.into());
        }
        let (new_folder, new_name) = target.entry()?.clone();
        let node = source.existing()?;
        let is_folder = state.node(node).kind() == Kind::Folder;
        if target.path != source.path && target.path.starts_with(&source.path) {
            return Err(Errno::INVAL.into());
        }
        if source.path != target.path && source.path.starts_with(&target.path) {
            return Err(Errno::NOTEMPTY.into());
        }
        if target.node == Some(node) {
            return Ok(());
        }
        state.check(old_folder, WRITE | SEARCH)?;
        state.check(new_folder, WRITE | SEARCH)?;
        if let Some(replaced) = target.node {
            match (is_folder, &state.node(replaced).contents) {
                (true, Contents::Folder(entries)) if !entries.is_empty() => {
                    return Err(Errno::NOTEMPTY.into());
                }
                (true, Contents::Folder(_)) => {}
                (true, _) => return Err(Errno::NOTDIR.into()),
                (false, Contents::Folder(_)) => return Err(Errno::ISDIR.into()),
                (false, _) => {}
            }
        }
        let renamed = |mode| EventKind::Modify(ModifyKind::Name(mode));
        let mut deliveries = state.tell(renamed(RenameMode::From), &source.path);
        if let Some(replaced) = target.node {
            state.folder_mut(new_folder)?.remove(&new_name);
            state.drop_name(replaced);
        }
        state.folder_mut(old_folder)?.remove(&old_name);
        state.folder_mut(new_folder)?.insert(new_name, node);
        for folder in [old_folder, new_folder] {
            state.touch_contents(folder);
        }
        state.touch(node);
        (deliveries.0).extend(state.tell(renamed(RenameMode::To), &target.path).0);
        drop(state);
        deliveries.hand_out();
        Ok(())
    }

    fn remove(&self, path: &Path, is_folder: bool) -> io::Result<()> {
        let mut state = self.state();
        let place = state.find(path, false)?;
        let node = place.existing()?;
        match (&state.node(node).contents, is_folder) {
            (Contents::Folder(_), false) => return Err(Errno::ISDIR.into()),
            (Contents::Folder(entries), true) if !entries.is_empty() => {
                return Err(Errno::NOTEMPTY.into());
            }
            (Contents::Folder(_), true) | (_, false) => {}
            (_, true) => return Err(Errno::NOTDIR.into()),
        }
        let (folder, name) = place.entry()?.clone();
        state.check(folder, WRITE | SEARCH)?;
        let kind = if is_folder {
            RemoveKind::Folder
        } else {
            RemoveKind::File
        };
        let deliveries = state.tell(EventKind::Remove(kind), &place.path);
        state.folder_mut(folder)?.remove(&name);
        state.touch_contents(folder);
        state.drop_name(node);
        drop(state);
        deliveries.hand_out();
        Ok(())
    }
}

impl FileSystem for Memory {
    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        let state = self.state();
        Ok(state.describe(state.find(path, true)?.existing()?))
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata> {
        let state = self.state();
        Ok(state.describe(state.find(path, false)?.existing()?))
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        let place = self.state().find(path, true)?;
        place.existing().map(|_| place.path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        let state = self.state();
        match &state.node(state.find(path, false)?.existing()?).contents {
            Contents::Link(target) => Ok(target.clone()),
            _ => Err(Errno::INVAL.into()),
        }
    }

    fn read_dir(&self, path: &Path) -> io::Result<Entries> {
        let state = self.state();
        let node = state.find(path, true)?.existing()?;
        let entries: Vec<_> = (state.folder(node)?.iter())
            .map(|(name, node)| {
                Ok(Entry {
                    name: name.clone(),
                    kind: state.node(*node).kind(),
                })
            })
            .collect();
        state.check(node, READ)?;
        Ok(Box::new(entries.into_iter()))
    }

    fn open_with(&self, path: &Path, open: Open) -> io::Result<File> {
        let mut state = self.state();
        let place = state.find(path, open.follow && !open.exclusive)?;
        let (node, deliveries) = match place.node {
            Some(_) if open.exclusive => return Err(Errno::EXIST.into()),
            Some(node) => {
                let kind = state.node(node).kind();
                if kind != Kind::File {
                    return Err(not_regular(kind));
                }
                let mut needed = 0;
                if open.read {
                    needed |= READ;
                }
                if open.write {
                    needed |= WRITE;
                }
                state.check(node, needed)?;
                let deliveries = if open.truncate && state.describe(node).size > 0 {
                    state.node_mut(node).contents = Contents::File(Arc::default());
                    state.touch_contents(node);
                    state.tell_names(EventKind::Modify(ModifyKind::Data(DataChange::Any)), node)
                } else {
                    Deliveries::default()
                };
                (node, deliveries)
            }
            None if open.create => {
                state.create(&place, Contents::File(Arc::default()), open.mode)?
            }
            None => return Err(Errno::NOENT.into()),
        };
        state.node_mut(node).opened += 1;
        drop(state);
        deliveries.hand_out();
        Ok(File::new(Opened {
            state: Arc::clone(&self.state),
            node,
            open,
            has_lock: AtomicBool::new(false),
        }))
    }

    fn create_dir_with(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.create(path, Contents::Folder(BTreeMap::new()), mode)
    }

    fn symlink(&self, target: &Path, link: &Path) -> io::Result<()> {
        if target.as_os_str().is_empty() {
            return Err(Errno::NOENT.into());
        }
        self.create(link, Contents::Link(target.to_owned()), 0o777)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.remove(path, false)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.remove(path, true)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.move_entry(from, to, true)
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.move_entry(from, to, false)
    }

    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        let mut state = self.state();
        let node = state.find(path, true)?.existing()?;
        let deliveries = state.change(node, |node| node.mode = mode & 0o7777);
        drop(state);
        deliveries.hand_out();
        Ok(())
    }

    fn user(&self) -> u32 {
        USER
    }

    fn check_writable(&self, path: &Path) -> io::Result<()> {
        let state = self.state();
        state.check(state.find(path, true)?.existing()?, WRITE)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        let mut state = self.state();
        let node = state.find(path, true)?.existing()?;
        state.folder(node)?;
        state.check(node, READ)?;
        state.sync(node);
        Ok(())
    }

    fn watcher(&self, changed: ChangeHandler) -> notify::Result<Box<dyn Watcher>> {
        let mut state = self.state();
        let id = state.next_watcher;
        state.next_watcher += 1;
        state.watches.insert(
            id,
            Watches {
                handler: Arc::new(Mutex::new(changed)),
                paths: BTreeMap::new(),
            },
        );
        Ok(Box::new(Following {
            state: Arc::clone(&self.state),
            id,
        }))
    }
}

impl State {
    fn node(&self, node: u64) -> &Node {
        &self.nodes[&node]
    }

    fn node_mut(&mut self, node: u64) -> &mut Node {
        self.nodes.get_mut(&node).expect("a used node stays")
    }

    fn folder(&self, node: u64) -> io::Result<&BTreeMap<OsString, u64>> {
        match &self.node(node).contents {
            Contents::Folder(entries) => Ok(entries),
            _ => Err(Errno::NOTDIR.into()),
        }
    }

    fn folder_mut(&mut self, node: u64) -> io::Result<&mut BTreeMap<OsString, u64>> {
        match &mut self.node_mut(node).contents {
            Contents::Folder(entries) => Ok(entries),
            _ => Err(Errno::NOTDIR.into()),
        }
    }

    /// Fails when the permission bits of a node lack one that is needed.
    fn check(&self, node: u64, needed: u32) -> io::Result<()> {
        if self.node(node).mode & needed == needed {
            Ok(())
        } else {
            Err(Errno::ACCESS.into())
        }
    }

    /// Follows a path from the top folder. With `follow`, also a link at its end.
    fn find(&self, path: &Path, follow: bool) -> io::Result<Place> {
        if path.as_os_str().is_empty() {
            return Err(Errno::NOENT.into());
        }
        let gives_name = matches!(path.components().next_back(), Some(Component::Normal(_)));
        let mut left: Vec<Component<'_>> = path.components().rev().collect();
        let mut trail: Vec<(u64, OsString)> = Vec::new();
        let mut node = ROOT;
        let mut links = 0;
        while let Some(part) = left.pop() {
            match part {
                Component::RootDir | Component::Prefix(_) => {
                    trail.clear();
                    node = ROOT;
                }
                Component::CurDir => {
                    self.folder(node)?;
                }
                Component::ParentDir => {
                    self.folder(node)?;
                    self.check(node, SEARCH)?;
                    if let Some((parent, _)) = trail.pop() {
                        node = parent;
                    }
                }
                Component::Normal(name) => {
                    let next = self.folder(node)?.get(name).copied();
                    self.check(node, SEARCH)?;
                    let Some(next) = next else {
                        if !left.is_empty() {
                            return Err(Errno::NOENT.into());
                        }
                        return Ok(Place {
                            path: names(&trail).join(name),
                            entry: Some((node, name.to_owned())),
                            node: None,
                        });
                    };
                    if let Contents::Link(target) = &self.node(next).contents
                        && (follow || !left.is_empty())
                    {
                        links += 1;
                        if links > MAX_LINKS {
                            return Err(Errno::LOOP.into());
                        }
                        left.extend(target.components().rev());
                        continue;
                    }
                    trail.push((node, name.to_owned()));
                    node = next;
                }
            }
        }
        Ok(Place {
            path: names(&trail),
            entry: trail.pop().filter(|_| gives_name),
            node: Some(node),
        })
    }

    fn add(&mut self, contents: Contents, mode: u32) -> u64 {
        let id = self.next_node;
        self.next_node += 1;
        let now = self.now();
        self.nodes.insert(
            id,
            Node {
                contents,
                mode,
                group: USER,
                attributes: Attributes::new(),
                modified: now,
                changed: now,
                names: 0,
                opened: 0,
                is_locked: false,
            },
        );
        id
    }

    /// Makes the missing entry at `place`.
    fn create(
        &mut self,
        place: &Place,
        contents: Contents,
        mode: u32,
    ) -> io::Result<(u64, Deliveries)> {
        let (folder, name) = place.entry()?.clone();
        self.check(folder, WRITE | SEARCH)?;
        let mode = match contents {
            Contents::Link(_) => mode,
            _ => mode & !HIDDEN_BITS,
        };
        let kind = match contents {
            Contents::Folder(_) => CreateKind::Folder,
            _ => CreateKind::File,
        };
        let node = self.add(contents, mode);
        self.node_mut(node).names = 1;
        self.folder_mut(folder)?.insert(name, node);
        self.touch_contents(folder);
        Ok((node, self.tell(EventKind::Create(kind), &place.path)))
    }

    /// A time after all earlier changes.
    fn now(&mut self) -> Moment {
        let mut now = Moment::from(SystemTime::now());
        if now <= self.last_change {
            now = self.last_change;
            now.nanoseconds += 1;
            if now.nanoseconds == 1_000_000_000 {
                now.seconds += 1;
                now.nanoseconds = 0;
            }
        }
        self.last_change = now;
        now
    }

    /// Notes that the attributes or names of a node changed.
    fn touch(&mut self, node: u64) {
        let now = self.now();
        self.node_mut(node).changed = now;
    }

    /// Notes that the contents of a node changed.
    fn touch_contents(&mut self, node: u64) {
        let now = self.now();
        let node = self.node_mut(node);
        node.modified = now;
        node.changed = now;
    }

    /// Changes the attributes of a node.
    fn change(&mut self, node: u64, change: impl FnOnce(&mut Node)) -> Deliveries {
        change(self.node_mut(node));
        self.touch(node);
        self.tell_names(
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
            node,
        )
    }

    /// Takes one name from a node, which goes away without names and handles.
    fn drop_name(&mut self, node: u64) {
        self.touch(node);
        self.node_mut(node).names -= 1;
        self.drop_unused(node);
    }

    fn drop_unused(&mut self, node: u64) {
        if self.node(node).names == 0 && self.node(node).opened == 0 {
            self.nodes.remove(&node);
            self.drop_synced(node);
        }
    }

    /// Forgets a synced node that no folder has, now or synced.
    fn drop_synced(&mut self, node: u64) {
        let is_unused = |synced: &Node| synced.names == 0;
        if !self.nodes.contains_key(&node) && self.synced.get(&node).is_some_and(is_unused) {
            self.synced.remove(&node);
        }
    }

    /// Has the contents of a file, or the names in a folder, survive a crash.
    fn sync(&mut self, id: u64) {
        let node = self.node(id).clone();
        let mut former = Vec::new();
        if let Contents::Folder(entries) = &node.contents {
            for child in entries.values() {
                let new = self.nodes[child].without_contents();
                self.synced.entry(*child).or_insert(new).names += 1;
            }
            if let Some(synced) = self.synced.get(&id)
                && let Contents::Folder(entries) = &synced.contents
            {
                former.extend(entries.values().copied());
            }
        }
        let names = self.synced.get(&id).map_or(0, |synced| synced.names);
        self.synced.insert(id, Node { names, ..node });
        for child in former {
            let synced = self
                .synced
                .get_mut(&child)
                .expect("a synced name has a node");
            synced.names -= 1;
            self.drop_synced(child);
        }
    }

    /// What is left of a node that has a name.
    fn after_crash(&self, id: u64, survives: impl Fn(Kind) -> bool) -> Node {
        let node = match (self.nodes.get(&id), self.synced.get(&id)) {
            (Some(now), _) if survives(now.kind()) => now.clone(),
            (_, Some(synced)) => synced.clone(),
            (now, None) => now.expect("a name has a node").without_contents(),
        };
        Node {
            names: 1,
            opened: 0,
            is_locked: false,
            ..node
        }
    }

    fn describe(&self, id: u64) -> Metadata {
        let node = self.node(id);
        Metadata {
            kind: node.kind(),
            size: match &node.contents {
                Contents::File(bytes) => bytes.len() as u64,
                Contents::Link(target) => target.as_os_str().len() as u64,
                Contents::Folder(_) => 0,
            },
            mode: node.mode,
            owner: USER,
            group: node.group,
            links: node.names,
            identity: Identity {
                volume: self.volume,
                index: id,
            },
            modified: node.modified,
            changed: node.changed,
        }
    }

    /// Every path of a node, without links.
    fn paths_of(&self, node: u64) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![(ROOT, PathBuf::from("/"))];
        while let Some((id, path)) = folders.pop() {
            if id == node {
                found.push(path.clone());
            }
            if let Contents::Folder(entries) = &self.node(id).contents {
                folders.extend((entries.iter()).map(|(name, id)| (*id, path.join(name))));
            }
        }
        found
    }

    /// The events of a change for all names of a node.
    fn tell_names(&self, kind: EventKind, node: u64) -> Deliveries {
        if self.watches.is_empty() {
            return Deliveries::default();
        }
        let paths = self.paths_of(node);
        Deliveries(
            (paths.iter())
                .flat_map(|path| self.tell(kind, path).0)
                .collect(),
        )
    }

    /// The nodes on the way to a path without links, each with the rest of the path.
    fn nodes_along<'a>(&self, path: &'a Path) -> Vec<(u64, &'a Path)> {
        let mut left = path.components();
        left.next();
        let mut found = vec![(ROOT, left.as_path())];
        let mut node = ROOT;
        while let Some(name) = left.next()
            && let Contents::Folder(entries) = &self.node(node).contents
            && let Some(next) = entries.get(name.as_os_str())
        {
            node = *next;
            found.push((node, left.as_path()));
        }
        found
    }

    /// The events of a change at `path` for the watchers that follow it.
    fn tell(&self, kind: EventKind, path: &Path) -> Deliveries {
        let mut deliveries = Deliveries::default();
        if self.watches.is_empty() {
            return deliveries;
        }
        let along = self.nodes_along(path);
        for watches in self.watches.values() {
            for (given, (node, depth)) in &watches.paths {
                let Some((_, below)) = along.iter().find(|(passed, _)| passed == node) else {
                    continue;
                };
                if below.components().count() <= 1 || *depth == RecursiveMode::Recursive {
                    let event = Event::new(kind).add_path(given.join(below));
                    (deliveries.0).push((Arc::clone(&watches.handler), event));
                }
            }
        }
        deliveries
    }
}

impl Node {
    /// A new entry as it is when only its name was synced.
    fn without_contents(&self) -> Self {
        let contents = match &self.contents {
            Contents::File(_) => Contents::File(Arc::default()),
            Contents::Folder(_) => Contents::Folder(BTreeMap::new()),
            Contents::Link(target) => Contents::Link(target.clone()),
        };
        Self {
            contents,
            names: 0,
            ..self.clone()
        }
    }

    fn kind(&self) -> Kind {
        match self.contents {
            Contents::File(_) => Kind::File,
            Contents::Folder(_) => Kind::Folder,
            Contents::Link(_) => Kind::Link,
        }
    }
}

/// The path of the folders on the way from the top.
fn names(trail: &[(u64, OsString)]) -> PathBuf {
    std::iter::once(OsStr::new("/"))
        .chain(trail.iter().map(|(_, name)| name.as_os_str()))
        .collect()
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An open file of a [`Memory`].
struct Opened {
    state: Arc<Mutex<State>>,
    node: u64,
    open: Open,
    has_lock: AtomicBool,
}

impl Opened {
    fn change(&self, change: impl FnOnce(&mut Node)) {
        let deliveries = lock(&self.state).change(self.node, change);
        deliveries.hand_out();
    }
}

impl Handle for Opened {
    fn metadata(&self) -> io::Result<Metadata> {
        Ok(lock(&self.state).describe(self.node))
    }

    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        if !self.open.read {
            return Err(Errno::BADF.into());
        }
        let state = lock(&self.state);
        let Contents::File(bytes) = &state.node(self.node).contents else {
            return Err(Errno::ISDIR.into());
        };
        let from = usize::try_from(offset).map_or(bytes.len(), |offset| offset.min(bytes.len()));
        let count = buffer.len().min(bytes.len() - from);
        buffer[..count].copy_from_slice(&bytes[from..from + count]);
        Ok(count)
    }

    fn write_at(&self, written: &[u8], offset: u64) -> io::Result<usize> {
        if !self.open.write {
            return Err(Errno::BADF.into());
        }
        if written.is_empty() {
            return Ok(0);
        }
        let mut state = lock(&self.state);
        let Contents::File(bytes) = &mut state.node_mut(self.node).contents else {
            return Err(Errno::ISDIR.into());
        };
        let from = if self.open.append {
            bytes.len()
        } else {
            usize::try_from(offset).map_err(|_| Errno::FBIG)?
        };
        let end = from.checked_add(written.len()).ok_or(Errno::FBIG)?;
        let bytes = Arc::make_mut(bytes);
        if bytes.len() < end {
            bytes.resize(end, 0);
        }
        bytes[from..end].copy_from_slice(written);
        state.touch_contents(self.node);
        let changed = EventKind::Modify(ModifyKind::Data(DataChange::Any));
        let deliveries = state.tell_names(changed, self.node);
        drop(state);
        deliveries.hand_out();
        Ok(written.len())
    }

    fn sync(&self) -> io::Result<()> {
        lock(&self.state).sync(self.node);
        Ok(())
    }

    fn set_mode(&self, mode: u32) -> io::Result<()> {
        self.change(|node| node.mode = mode & 0o7777);
        Ok(())
    }

    fn set_modified(&self, time: Moment) -> io::Result<()> {
        self.change(|node| node.modified = time);
        Ok(())
    }

    fn set_owner(&self, owner: Option<u32>, group: Option<u32>) -> io::Result<()> {
        if owner.is_some_and(|owner| owner != USER) {
            return Err(Errno::PERM.into());
        }
        self.change(|node| node.group = group.unwrap_or(node.group));
        Ok(())
    }

    fn attributes(&self) -> io::Result<Attributes> {
        Ok(lock(&self.state).node(self.node).attributes.clone())
    }

    fn set_attribute(&self, name: &[u8], value: Option<&[u8]>) -> io::Result<()> {
        if !name.starts_with(b"user.") {
            return Err(Errno::NOTSUP.into());
        }
        if value.is_none() && !self.attributes()?.contains_key(name) {
            return Err(Errno::NODATA.into());
        }
        self.change(|node| {
            match value {
                Some(value) => node.attributes.insert(name.to_vec(), value.to_vec()),
                None => node.attributes.remove(name),
            };
        });
        Ok(())
    }

    fn try_lock(&self) -> io::Result<bool> {
        if self.has_lock.load(Ordering::Acquire) {
            return Ok(true);
        }
        let mut state = lock(&self.state);
        let node = state.node_mut(self.node);
        if node.is_locked {
            return Ok(false);
        }
        node.is_locked = true;
        self.has_lock.store(true, Ordering::Release);
        Ok(true)
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        let node = state.node_mut(self.node);
        node.opened -= 1;
        if self.has_lock.load(Ordering::Acquire) {
            node.is_locked = false;
        }
        state.drop_unused(self.node);
    }
}

/// A watcher of a [`Memory`].
struct Following {
    state: Arc<Mutex<State>>,
    id: u64,
}

impl Following {
    fn with_paths<T>(&self, use_paths: impl FnOnce(&mut Watches) -> T) -> T {
        let mut state = lock(&self.state);
        use_paths(
            state
                .watches
                .get_mut(&self.id)
                .expect("it stays until the watcher goes"),
        )
    }
}

impl Watcher for Following {
    fn watch(&mut self, path: &Path, depth: RecursiveMode) -> notify::Result<()> {
        let node = lock(&self.state).find(path, true)?.existing();
        let node = node.map_err(|_| notify::Error::path_not_found().add_path(path.to_owned()))?;
        self.with_paths(|watches| watches.paths.insert(path.to_owned(), (node, depth)));
        Ok(())
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.with_paths(|watches| watches.paths.remove(path))
            .map(drop)
            .ok_or_else(|| notify::Error::watch_not_found().add_path(path.to_owned()))
    }
}

impl Drop for Following {
    fn drop(&mut self) {
        lock(&self.state).watches.remove(&self.id);
    }
}
