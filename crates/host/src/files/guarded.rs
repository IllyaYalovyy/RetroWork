//! Files that ask before each use.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use notify::RecursiveMode;

use super::{
    Attributes, ChangeHandler, Disk, Entries, File, FileSystem, Files, Handle, Metadata, Moment,
    Open, Watcher,
};

/// What is about to happen to a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Somebody looks at it.
    Read,
    /// It is made, written, moved or removed.
    Change,
    /// It gets other permission bits, another owner or other attributes.
    Properties,
    /// Somebody begins to follow its changes.
    Watch,
}

type Guard = Arc<dyn Fn(Access, &Path) -> io::Result<()> + Send + Sync>;

/// Files that ask a guard before each use, for tests of what fails or takes long.
///
/// The guard may wait. When it gives an error, the use fails with that. It is
/// asked again for each read and write of an open file, by the path the file
/// was opened at. Clones have the same guard.
#[derive(Clone)]
pub struct Guarded {
    files: Files,
    guard: Arc<RwLock<Guard>>,
}

impl Guarded {
    /// Lets `files` only be used as `guard` agrees to.
    pub fn new(
        files: Files,
        guard: impl Fn(Access, &Path) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        let guard: Guard = Arc::new(guard);
        Self {
            files,
            guard: Arc::new(RwLock::new(guard)),
        }
    }

    /// The files of this computer, which `guard` can be set for later.
    pub fn disk() -> Self {
        Self::new(Arc::new(Disk), |_, _| Ok(()))
    }

    /// Asks another guard from now on, also about files that are open already.
    pub fn set_guard(
        &self,
        guard: impl Fn(Access, &Path) -> io::Result<()> + Send + Sync + 'static,
    ) {
        *self.guard.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(guard);
    }

    /// Holds the first use that `is_it` picks until the test lets it go on. This takes
    /// the place of the guard.
    pub fn pause(&self, is_it: impl Fn(Access, &Path) -> bool + Send + Sync + 'static) -> Paused {
        let has_come = Arc::new(AtomicBool::new(false));
        let comes = Arc::clone(&has_come);
        let (go_on, goes_on) = mpsc::channel();
        let once = Mutex::new(Some(goes_on));
        self.set_guard(move |access, path| {
            if !is_it(access, path) {
                return Ok(());
            }
            let first = once.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some(goes_on) = first else {
                return Ok(());
            };
            comes.store(true, Ordering::Release);
            // Nothing is received when it may go on.
            goes_on.recv().map_or(Ok(()), Err)
        });
        Paused { has_come, go_on }
    }

    fn ask(&self, access: Access, path: &Path) -> io::Result<()> {
        // It is not locked while it waits, as others may need it.
        let guard = Arc::clone(&self.guard.read().unwrap_or_else(PoisonError::into_inner));
        guard(access, path)
    }

    /// The files, once the guard has agreed.
    fn read(&self, path: &Path) -> io::Result<&Files> {
        self.ask(Access::Read, path).map(|()| &self.files)
    }

    fn change(&self, path: &Path) -> io::Result<&Files> {
        self.ask(Access::Change, path).map(|()| &self.files)
    }

    fn properties(&self, path: &Path) -> io::Result<&Files> {
        self.ask(Access::Properties, path).map(|()| &self.files)
    }
}

/// The use of a file that [`Guarded::pause`] holds. It goes on when this is dropped.
pub struct Paused {
    has_come: Arc<AtomicBool>,
    go_on: Sender<io::Error>,
}

impl Paused {
    /// Whether the use is waiting, or was.
    pub fn has_come(&self) -> bool {
        self.has_come.load(Ordering::Acquire)
    }

    /// Waits until the use has come, and panics after `limit`. The calling thread must
    /// have nothing to do for that.
    pub fn wait(&self, limit: Duration) {
        let start = Instant::now();
        while !self.has_come() {
            assert!(start.elapsed() < limit, "nothing uses the file in time");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Lets the use fail.
    pub fn fail(self, error: io::Error) {
        let _ = self.go_on.send(error);
    }
}

impl FileSystem for Guarded {
    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        self.read(path)?.metadata(path)
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata> {
        self.read(path)?.symlink_metadata(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.read(path)?.canonicalize(path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.read(path)?.read_link(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Entries> {
        self.read(path)?.read_dir(path)
    }

    fn open_with(&self, path: &Path, open: Open) -> io::Result<File> {
        let files = if open.write || open.create {
            self.change(path)?
        } else {
            self.read(path)?
        };
        Ok(File::new(GuardedHandle {
            file: files.open_with(path, open)?,
            path: path.to_owned(),
            guard: self.clone(),
        }))
    }

    fn create_dir_with(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.change(path)?.create_dir_with(path, mode)
    }

    fn symlink(&self, target: &Path, link: &Path) -> io::Result<()> {
        self.change(link)?.symlink(target, link)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.change(path)?.remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.change(path)?.remove_dir(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.change(from)?;
        self.change(to)?.rename(from, to)
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.change(from)?;
        self.change(to)?.rename_new(from, to)
    }

    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.properties(path)?.set_mode(path, mode)
    }

    fn user(&self) -> u32 {
        self.files.user()
    }

    fn check_writable(&self, path: &Path) -> io::Result<()> {
        self.read(path)?.check_writable(path)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.change(path)?.sync_dir(path)
    }

    fn watcher(&self, changed: ChangeHandler) -> notify::Result<Box<dyn Watcher>> {
        Ok(Box::new(GuardedWatcher {
            watcher: self.files.watcher(changed)?,
            guard: self.clone(),
        }))
    }
}

/// A watcher of a [`Guarded`].
struct GuardedWatcher {
    watcher: Box<dyn Watcher>,
    guard: Guarded,
}

impl Watcher for GuardedWatcher {
    fn watch(&mut self, path: &Path, depth: RecursiveMode) -> notify::Result<()> {
        self.guard.ask(Access::Watch, path)?;
        self.watcher.watch(path, depth)
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.watcher.unwatch(path)
    }
}

/// An open file of a [`Guarded`].
struct GuardedHandle {
    file: File,
    path: PathBuf,
    guard: Guarded,
}

impl GuardedHandle {
    fn read(&self) -> io::Result<&File> {
        self.guard.ask(Access::Read, &self.path)?;
        Ok(&self.file)
    }

    fn change(&self) -> io::Result<&File> {
        self.guard.ask(Access::Change, &self.path)?;
        Ok(&self.file)
    }

    fn properties(&self) -> io::Result<&File> {
        self.guard.ask(Access::Properties, &self.path)?;
        Ok(&self.file)
    }
}

impl Handle for GuardedHandle {
    fn metadata(&self) -> io::Result<Metadata> {
        self.read()?.metadata()
    }

    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        self.read()?.read_at(buffer, offset)
    }

    fn write_at(&self, bytes: &[u8], offset: u64) -> io::Result<usize> {
        self.change()?.write_at(bytes, offset)
    }

    fn sync(&self) -> io::Result<()> {
        self.change()?.sync()
    }

    fn set_mode(&self, mode: u32) -> io::Result<()> {
        self.properties()?.set_mode(mode)
    }

    fn set_modified(&self, time: Moment) -> io::Result<()> {
        self.properties()?.set_modified(time)
    }

    fn set_owner(&self, owner: Option<u32>, group: Option<u32>) -> io::Result<()> {
        self.properties()?.set_owner(owner, group)
    }

    fn attributes(&self) -> io::Result<Attributes> {
        self.read()?.attributes()
    }

    fn set_attribute(&self, name: &[u8], value: Option<&[u8]>) -> io::Result<()> {
        self.properties()?.set_attribute(name, value)
    }

    fn try_lock(&self) -> io::Result<bool> {
        self.file.try_lock()
    }
}
