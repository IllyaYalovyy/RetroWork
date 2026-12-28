//! Files behind one interface, whatever keeps them.
//!
//! Code uses a [`FileSystem`] in place of `std::fs`. [`Disk`] is the one of the
//! computer it runs on, [`Memory`] keeps its files itself. The names and rules
//! are those of `std::fs`, except where a method says otherwise.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Deref,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use notify::{Event, RecursiveMode};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

mod disk;
mod guarded;
mod memory;
mod temporary;
pub mod walk;

pub use disk::Disk;
pub use guarded::{Access, Guarded, Paused};
pub use memory::Memory;
pub use temporary::{RANDOM_LETTERS, TemporaryFile, TemporaryFolder};

/// Files shared by everything that runs beside them.
pub type Files = Arc<dyn FileSystem>;

/// The entries of a folder, in no particular order.
pub type Entries = Box<dyn Iterator<Item = io::Result<Entry>> + Send>;

/// Called for each change that a [`Watcher`] sees. It does not hear that something was
/// only read, which whoever follows a folder does all the time.
pub type ChangeHandler = Box<dyn FnMut(notify::Result<Event>) + Send>;

/// Reports what changes at the paths it follows, until it is dropped.
pub trait Watcher: Send {
    /// Follows a file, or a folder with its entries. Fails when it is missing.
    fn watch(&mut self, path: &Path, depth: RecursiveMode) -> notify::Result<()>;

    /// Stops following a path, written as it was given to [`Self::watch`].
    fn unwatch(&mut self, path: &Path) -> notify::Result<()>;
}

/// The files of one place.
///
/// Any method may wait for the device that keeps the files.
pub trait FileSystem: Send + Sync {
    /// Describes what is at `path`, after following links.
    fn metadata(&self, path: &Path) -> io::Result<Metadata>;

    /// Describes what is at `path` itself, which may be a link.
    fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata>;

    /// The absolute path of an existing entry, without links, `.` and `..`.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;

    /// Where the link at `path` points, as it was written.
    fn read_link(&self, path: &Path) -> io::Result<PathBuf>;

    /// Lists a folder.
    fn read_dir(&self, path: &Path) -> io::Result<Entries>;

    /// Opens a regular file. Anything else is refused, so opening never waits
    /// for another program and never disturbs a device.
    fn open_with(&self, path: &Path, open: Open) -> io::Result<File>;

    /// Makes a folder with these permission bits, less those that the system
    /// takes away from every new entry.
    fn create_dir_with(&self, path: &Path, mode: u32) -> io::Result<()>;

    /// Makes a link at `link` that points to `target`.
    fn symlink(&self, target: &Path, link: &Path) -> io::Result<()>;

    /// Removes a file or a link, but no folder.
    fn remove_file(&self, path: &Path) -> io::Result<()>;

    /// Removes an empty folder.
    fn remove_dir(&self, path: &Path) -> io::Result<()>;

    /// Gives an entry another name, and replaces a file that has it.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Gives an entry another name, and fails with
    /// [`AlreadyExists`](io::ErrorKind::AlreadyExists) when it is taken.
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Sets the permission bits of a file or folder, after following links.
    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()>;

    /// The user whose rights apply to these files.
    fn user(&self) -> u32;

    /// Fails when this user may not write to the file or folder.
    fn check_writable(&self, path: &Path) -> io::Result<()>;

    /// Makes the names in a folder survive a crash of the computer.
    fn sync_dir(&self, path: &Path) -> io::Result<()>;

    /// Starts a watcher that follows no path yet.
    fn watcher(&self, changed: ChangeHandler) -> notify::Result<Box<dyn Watcher>>;

    /// Opens a file for reading.
    fn open(&self, path: &Path) -> io::Result<File> {
        self.open_with(path, Open::read())
    }

    /// Whether something is at `path`, after following links. False as well when
    /// it cannot be seen.
    fn exists(&self, path: &Path) -> bool {
        self.metadata(path).is_ok()
    }

    /// Whether a file is at `path`, after following links.
    fn is_file(&self, path: &Path) -> bool {
        self.metadata(path).is_ok_and(|found| found.is_file())
    }

    /// Whether a folder is at `path`, after following links.
    fn is_dir(&self, path: &Path) -> bool {
        self.metadata(path).is_ok_and(|found| found.is_dir())
    }

    /// Reads a whole file.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.read_up_to(path, u64::MAX)
    }

    /// Reads a whole file of at most `limit` bytes. A larger one fails with
    /// [`FileTooLarge`](io::ErrorKind::FileTooLarge).
    fn read_up_to(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.read_into(path, limit, &mut bytes)?;
        Ok(bytes)
    }

    /// Reads a file as [`Self::read_up_to`] does, and puts it in the place of what is in
    /// `bytes`. This saves asking for new memory for each of many files.
    fn read_into(&self, path: &Path, limit: u64, bytes: &mut Vec<u8>) -> io::Result<()> {
        bytes.clear();
        let file = self.open(path)?;
        let size = file.metadata()?.size;
        let too_large = || io::Error::from(io::ErrorKind::FileTooLarge);
        if size > limit {
            return Err(too_large());
        }
        bytes.reserve(usize::try_from(size).unwrap_or_default());
        // The file may grow while it is read.
        file.take(limit.saturating_add(1)).read_to_end(bytes)?;
        if bytes.len() as u64 > limit {
            return Err(too_large());
        }
        Ok(())
    }

    /// Reads a whole file of UTF-8 text.
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        self.read_to_string_up_to(path, u64::MAX)
    }

    /// Reads a whole file of UTF-8 text of at most `limit` bytes.
    fn read_to_string_up_to(&self, path: &Path, limit: u64) -> io::Result<String> {
        String::from_utf8(self.read_up_to(path, limit)?).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            )
        })
    }

    /// Writes a file in place. A crash can leave a part of it, so use a
    /// [`TemporaryFile`] for what must not get lost.
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.open_with(path, Open::write())?.write_all(bytes)
    }

    /// Makes a folder that everybody may read.
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.create_dir_with(path, 0o777)
    }

    /// Makes a folder and those above it. Does nothing when it is there.
    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.create_dir_all_with(path, 0o777)
    }

    /// Makes a folder and those above it, and gives the rights `mode` to those that it
    /// makes, as far as the user lets new files have them.
    fn create_dir_all_with(&self, path: &Path, mode: u32) -> io::Result<()> {
        if path.as_os_str().is_empty() || self.is_dir(path) {
            return Ok(());
        }
        match self.create_dir_with(path, mode) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let parent = path.parent().ok_or(error)?;
                self.create_dir_all_with(parent, mode)?;
                self.create_dir_all_with(path, mode)
            }
            // Somebody else may have made it in the meantime.
            Err(_) if self.is_dir(path) => Ok(()),
            result => result,
        }
    }

    /// Makes a folder and those above it, and has them survive a crash of the
    /// computer.
    fn create_dir_all_synced(&self, path: &Path) -> io::Result<()> {
        let folders = path.ancestors();
        let missing: Vec<_> = folders.take_while(|folder| !self.exists(folder)).collect();
        self.create_dir_all(path)?;
        let mut above = missing.iter().filter_map(|folder| folder.parent());
        above.try_for_each(|folder| self.sync_dir(folder))
    }

    /// Removes a folder and everything in it. Links are removed, not followed.
    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        if !self.symlink_metadata(path)?.is_dir() {
            return Err(Errno::NOTDIR.into());
        }
        // A path through one of the entries would stop working on the way.
        let folder = self.canonicalize(path)?;
        for entry in self.read_dir(&folder)? {
            let entry = entry?;
            let inner = folder.join(entry.name);
            let removed = match entry.kind {
                Kind::Folder => self.remove_dir_all(&inner),
                _ => self.remove_file(&inner),
            };
            match removed {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        self.remove_dir(&folder)
    }
}

/// What an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    /// A regular file.
    File,
    /// A folder.
    Folder,
    /// A link to another path.
    Link,
    /// The place where a program listens for others.
    Socket,
    /// A pipe or a device.
    Other,
}

/// One name in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The name without the folder.
    pub name: OsString,
    /// What has this name. Links are not followed.
    pub kind: Kind,
}

/// Tells one file from all others, however its name is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Identity {
    /// The file system that has the file.
    pub volume: u64,
    /// Its number there.
    pub index: u64,
}

/// A point in time as files keep it.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Moment {
    /// Whole seconds since 1970, negative before it.
    pub seconds: i64,
    /// The rest, below one second.
    pub nanoseconds: u32,
}

impl From<SystemTime> for Moment {
    fn from(time: SystemTime) -> Self {
        match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(since) => Self {
                seconds: since.as_secs().cast_signed(),
                nanoseconds: since.subsec_nanos(),
            },
            Err(error) => {
                let before = error.duration();
                let nanoseconds = before.subsec_nanos();
                Self {
                    seconds: -before.as_secs().cast_signed() - i64::from(nanoseconds > 0),
                    nanoseconds: (1_000_000_000 - nanoseconds) % 1_000_000_000,
                }
            }
        }
    }
}

impl From<Moment> for SystemTime {
    fn from(moment: Moment) -> Self {
        let seconds = Duration::from_secs(moment.seconds.unsigned_abs());
        let whole = if moment.seconds < 0 {
            Self::UNIX_EPOCH - seconds
        } else {
            Self::UNIX_EPOCH + seconds
        };
        whole + Duration::from_nanos(moment.nanoseconds.into())
    }
}

/// What a file system knows about an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Metadata {
    /// What the entry is.
    pub kind: Kind,
    /// Its bytes; of a link, those of the path it holds.
    pub size: u64,
    /// The twelve permission bits.
    pub mode: u32,
    /// The user it belongs to.
    pub owner: u32,
    /// The group it belongs to.
    pub group: u32,
    /// How many names it has.
    pub links: u64,
    /// Which file it is.
    pub identity: Identity,
    /// When its contents changed.
    pub modified: Moment,
    /// When its contents, name or attributes changed. A program cannot set it.
    pub changed: Moment,
}

impl Metadata {
    /// Whether it is a regular file.
    pub fn is_file(&self) -> bool {
        self.kind == Kind::File
    }

    /// Whether it is a folder.
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Folder
    }

    /// Whether it is a link.
    pub fn is_symlink(&self) -> bool {
        self.kind == Kind::Link
    }
}

/// How a file is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Open {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    exclusive: bool,
    follow: bool,
    mode: u32,
}

impl Open {
    const NOTHING: Self = Self {
        read: false,
        write: false,
        append: false,
        truncate: false,
        create: false,
        exclusive: false,
        follow: true,
        mode: 0o666,
    };

    /// For reading an existing file.
    pub fn read() -> Self {
        Self {
            read: true,
            ..Self::NOTHING
        }
    }

    /// For writing a file from its start. Makes it, or empties it.
    pub fn write() -> Self {
        Self {
            write: true,
            truncate: true,
            create: true,
            ..Self::NOTHING
        }
    }

    /// For writing at the end of a file. Makes it when it is missing.
    pub fn append() -> Self {
        Self {
            write: true,
            append: true,
            create: true,
            ..Self::NOTHING
        }
    }

    /// For reading and writing an existing file, which stays as it is.
    pub fn change() -> Self {
        Self {
            read: true,
            write: true,
            ..Self::NOTHING
        }
    }

    /// For reading and writing a new file. Fails when the name is taken.
    pub fn new_file() -> Self {
        Self {
            read: true,
            write: true,
            create: true,
            exclusive: true,
            ..Self::NOTHING
        }
    }

    /// Makes the file when it is missing.
    pub fn or_create(mut self) -> Self {
        self.create = true;
        self
    }

    /// Works also for a file that this user may only write.
    pub fn without_reading(mut self) -> Self {
        self.read = false;
        self
    }

    /// Fails when the path ends in a link.
    pub fn without_following(mut self) -> Self {
        self.follow = false;
        self
    }

    /// The permission bits of a file that is made, less those that the system
    /// takes away from every new entry.
    pub fn with_mode(mut self, mode: u32) -> Self {
        self.mode = mode;
        self
    }
}

/// The extended attributes of a file by name.
pub type Attributes = BTreeMap<Vec<u8>, Vec<u8>>;

/// What a file system gives for an open file.
///
/// It stays the same file when its name is removed or given to another.
pub trait Handle: Send + Sync {
    /// Describes the file.
    fn metadata(&self) -> io::Result<Metadata>;

    /// Reads from `offset`. Returns 0 at the end of the file.
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize>;

    /// Writes at `offset`, or at the end of a file opened for appending.
    fn write_at(&self, bytes: &[u8], offset: u64) -> io::Result<usize>;

    /// Makes the contents survive a crash of the computer.
    fn sync(&self) -> io::Result<()>;

    /// Sets the permission bits.
    fn set_mode(&self, mode: u32) -> io::Result<()>;

    /// Sets when the contents changed, for a copy that has to look as old as they are.
    fn set_modified(&self, time: Moment) -> io::Result<()>;

    /// Gives the file to another user, group or both.
    fn set_owner(&self, owner: Option<u32>, group: Option<u32>) -> io::Result<()>;

    /// Reads the extended attributes. Empty when the file system has none, and
    /// an error when they take more than 1 MiB.
    fn attributes(&self) -> io::Result<Attributes>;

    /// Sets an extended attribute, or removes it.
    fn set_attribute(&self, name: &[u8], value: Option<&[u8]>) -> io::Result<()>;

    /// Locks the file for this handle until it is dropped. Returns false when
    /// another handle has it locked.
    fn try_lock(&self) -> io::Result<bool>;
}

/// An open file with a position. Clones share the file, but not the position.
#[derive(Clone)]
pub struct File {
    handle: Arc<dyn Handle>,
    position: u64,
}

impl File {
    /// An open file at its start.
    pub fn new(handle: impl Handle + 'static) -> Self {
        Self {
            handle: Arc::new(handle),
            position: 0,
        }
    }
}

impl fmt::Debug for File {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("File")
            .field("identity", &self.metadata().map(|found| found.identity))
            .field("position", &self.position)
            .finish()
    }
}

impl Deref for File {
    type Target = dyn Handle;

    fn deref(&self) -> &Self::Target {
        self.handle.as_ref()
    }
}

impl Read for File {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.handle.read_at(buffer, self.position)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Write for File {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.handle.write_at(bytes, self.position)?;
        self.position += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for File {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.metadata()?.size.checked_add_signed(offset),
        };
        self.position = position.ok_or(Errno::INVAL)?;
        Ok(self.position)
    }
}

/// Why something other than a regular file is not opened.
fn not_regular(kind: Kind) -> io::Error {
    match kind {
        Kind::Folder => Errno::ISDIR.into(),
        Kind::Link => Errno::LOOP.into(),
        _ => io::Error::new(io::ErrorKind::InvalidInput, "it is not a regular file"),
    }
}
