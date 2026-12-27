//! Bounded UTF-8 file snapshots and conflict-checked replacement.
//!
//! These operations perform filesystem I/O and belong on a worker thread.
//! Snapshots preserve BOMs and line endings without interpreting them.

use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, TryLockError, Weak},
};

use ropey::Rope;
use sha2::{Digest as _, Sha256};

use crate::words::size;

mod view;

pub use view::FileView;

/// A file operation that could not complete. Failed saves retain the loaded baseline.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    /// Reading or writing failed in the operating system.
    Io(#[from] std::io::Error),
    #[error("could not finish writing the new file, which may contain partial data: {0}")]
    /// Writing the replacement file failed part-way, so it may be incomplete.
    WriteNew(#[source] std::io::Error),
    #[error("could not preserve file metadata: {0}")]
    /// The file's permissions or ownership could not be copied to the replacement.
    Metadata(#[source] std::io::Error),
    #[error("not a regular file")]
    /// The path is not a regular file, such as a device or pipe.
    NotRegular,
    #[error("the text is larger than {}", size(*.0))]
    /// The text is larger than the limit; holds the limit in bytes.
    TooLarge(u64),
    #[error("file is not UTF-8 text")]
    /// The bytes are not valid UTF-8.
    InvalidUtf8,
    #[error("it is not text")]
    /// The bytes are not text in any encoding.
    NotText,
    #[error("file changed on disk; reload or resolve the conflict before saving")]
    /// The file on disk differs from the text this document was loaded from.
    Conflict,
    #[error("file is read-only")]
    /// The file is read-only.
    ReadOnly,
    #[error("atomic replacement would break hard links")]
    /// Replacing the file would break its other hard links.
    HardLinks,
    #[error("it is a symbolic link")]
    /// The path is a symbolic link where a file is required.
    SymbolicLink,
    #[error("it is a directory")]
    /// The path is a directory where a file is required.
    Directory,
    #[error("nothing was overwritten: it changed since you were asked; use Save As again")]
    /// The destination of Save As changed after the user was asked.
    DestinationChanged,
}

/// The path that names `path`'s physical file, so every supported alias maps to one key.
///
/// Symlinks, `.`, `..`, repeated separators and relative paths resolve to the
/// canonical absolute path. A missing file keeps its resolved directory and name,
/// so a deleted document still matches its aliases. A path whose directory is
/// also missing is returned unchanged.
///
/// Hard links, bind mounts, case-insensitive spellings and dangling symlinks are
/// not recognized: each remains its own document. Only metadata is read, but it
/// can still block on a slow filesystem.
pub fn identity(path: &Path) -> PathBuf {
    if let Ok(resolved) = fs::canonicalize(path) {
        return resolved;
    }
    let resolved = path.file_name().and_then(|name| {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        let parent = fs::canonicalize(parent.unwrap_or(Path::new("."))).ok()?;
        Some(parent.join(name))
    });
    resolved.unwrap_or_else(|| path.to_path_buf())
}

/// Runs the final version check and replacement exclusively for this path.
/// Returns `None` if another workbench writer is publishing it. Stage and
/// flush the replacement first. Other processes can still change the file.
pub fn try_file_publication<T>(path: &Path, publish: impl FnOnce() -> T) -> Option<T> {
    static FILES: Mutex<BTreeMap<PathBuf, Weak<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    let path = identity(path);
    let writer = {
        let mut files = FILES.lock().unwrap();
        files.retain(|_, writer| writer.strong_count() > 0);
        let entry = files.entry(path).or_default();
        entry.upgrade().unwrap_or_else(|| {
            let writer = Arc::new(Mutex::new(()));
            *entry = Arc::downgrade(&writer);
            writer
        })
    };
    let _guard = match writer.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
        Err(TryLockError::WouldBlock) => return None,
    };
    Some(publish())
}

/// Identifies one existing file independently of how its name is spelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct FileIdentity {
    volume: u64,
    index: u64,
}

impl FileIdentity {
    /// Captures identity for a normalized path. This may perform filesystem I/O.
    pub fn at(path: &Path) -> Option<Self> {
        named_file(path).ok()?.1
    }

    /// Captures identity from an open descriptor and its metadata.
    pub fn from_file(file: &File, metadata: &Metadata) -> Option<Self> {
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = file;
            Some(Self {
                volume: metadata.dev(),
                index: metadata.ino(),
            })
        }
        #[cfg(windows)]
        {
            let handle = winapi_util::Handle::from_file(file.try_clone().ok()?);
            let info = winapi_util::file::information(&handle).ok()?;
            let index = info.file_index();
            (index != 0).then_some(Self {
                volume: info.volume_serial_number(),
                index,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = file;
            None
        }
    }
}

/// Reads the named entry without following a final symlink.
fn named_file(path: &Path) -> std::io::Result<(Metadata, Option<FileIdentity>)> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let file = windows_open_options().access_mode(0).open(path)?;
        let metadata = file.metadata()?;
        let identity = FileIdentity::from_file(&file, &metadata);
        Ok((metadata, identity))
    }
    #[cfg(not(windows))]
    {
        let metadata = fs::symlink_metadata(path)?;
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            metadata.is_file().then(|| FileIdentity {
                volume: metadata.dev(),
                index: metadata.ino(),
            })
        };
        #[cfg(not(unix))]
        let identity = None;
        Ok((metadata, identity))
    }
}

/// What one bounded read found at a document's path.
#[derive(Debug)]
pub enum Disk {
    /// The file loaded as a new baseline.
    Present(DocumentFile),
    /// Nothing exists at the path any more.
    Missing,
    /// A regular file whose contents could not be read due to permissions.
    ReadDenied {
        /// Why the file could not be read.
        reason: String,
        /// What could be learned about the file without reading it.
        metadata: Metadata,
        /// Which file it is, when the system can tell.
        identity: Option<FileIdentity>,
    },
    /// Something exists that cannot be a document: the reason is for display.
    Unreadable(String, Option<FileIdentity>),
}

/// Exclusively creates the resolved path, writes its contents and flushes them.
/// Leaves the new entry in place on a write error, since the name may already
/// identify a different file by the time cleanup runs.
fn create_new_file(path: &Path, text: &str) -> Result<File, FileError> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(FileError::WriteNew)?;
    Ok(file)
}

/// What a Save As destination holds, with its path resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    /// Nothing exists at the path.
    New(PathBuf),
    /// A regular file that may be replaced once the user agrees.
    Existing(Replacement),
}

impl Destination {
    /// Looks at what `path` holds, resolving its parent directory but never
    /// following a symlink at the name itself. Refuses symlinks, directories,
    /// other special files and files that cannot be written.
    ///
    /// Streams the entire existing file if readable, otherwise checks metadata.
    /// Call it on a worker thread.
    pub fn inspect(path: &Path) -> Result<Self, FileError> {
        let path = resolve(path)?;
        let (metadata, identity) = match named_file(&path) {
            Ok(entry) => entry,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::New(path));
            }
            Err(error) => return Err(error.into()),
        };
        require_regular(&metadata)?;
        let (_, _, version) = inspect_existing(&path, &metadata, identity, true)?;
        Ok(Self::Existing(Replacement { path, version }))
    }

    /// The inspected identity of an existing file, when available.
    pub fn file_identity(&self) -> Option<FileIdentity> {
        match self {
            Self::New(_) => None,
            Self::Existing(target) => target.version.identity,
        }
    }

    /// The resolved path.
    pub fn path(&self) -> &Path {
        match self {
            Self::New(path) => path,
            Self::Existing(replacement) => &replacement.path,
        }
    }
}

/// An existing file as it was when the user was asked to replace it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    path: PathBuf,
    version: Version,
}

impl Replacement {
    /// The resolved path of the file to replace.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Holds the inspected file open and verifies its current version and writability.
    fn unchanged(&self) -> Result<(File, Metadata), FileError> {
        let still_names_version = || {
            named_file(&self.path)
                .is_ok_and(|(metadata, identity)| self.version.matches_entry(&metadata, identity))
        };
        let (metadata, identity) = match named_file(&self.path) {
            Ok((metadata, identity)) if self.version.matches_entry(&metadata, identity) => {
                (metadata, identity)
            }
            Err(error)
                if !matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(error.into());
            }
            _ => return Err(FileError::DestinationChanged),
        };
        let (file, metadata, current) = match inspect_existing(
            &self.path,
            &metadata,
            identity,
            self.version.digest.is_some(),
        ) {
            Err(_) if !still_names_version() => return Err(FileError::DestinationChanged),
            inspected => inspected?,
        };
        if current != self.version {
            return Err(FileError::DestinationChanged);
        }
        Ok((file, metadata))
    }
}

/// Identifies one state of a file: which file it is, its size, the times its
/// contents and metadata last changed, and a digest when the file can be read.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Version {
    stamp: Stamp,
    identity: Option<FileIdentity>,
    digest: Option<[u8; 32]>,
}

impl Version {
    fn matches_entry(&self, metadata: &Metadata, identity: Option<FileIdentity>) -> bool {
        metadata.is_file() && stamp(metadata) == self.stamp && identity == self.identity
    }

    /// Hashes a freshly opened descriptor up to its recorded size and checks
    /// that it still has the same length and metadata after the read.
    fn read(
        mut file: &File,
        initial: Stamp,
        identity: Option<FileIdentity>,
    ) -> Result<Self, FileError> {
        let size = initial.size;
        let mut digest = Sha256::new();
        if std::io::copy(&mut file.take(size), &mut digest)? != size
            || file.read(&mut [0])? != 0
            || stamp(&file.metadata()?) != initial
        {
            return Err(FileError::DestinationChanged);
        }
        Ok(Self {
            stamp: initial,
            identity,
            digest: Some(digest.finalize().into()),
        })
    }
}

/// Opens a writable target without truncating it. A write-only descriptor
/// still provides checked metadata and lets staging preserve its attributes.
fn inspect_existing(
    path: &Path,
    named: &Metadata,
    named_identity: Option<FileIdentity>,
    hash_contents: bool,
) -> Result<(File, Metadata, Version), FileError> {
    check_writable(path, named)?;
    let (file, metadata, readable) = match open_checked(path, false) {
        Ok((file, metadata)) => (file, metadata, true),
        Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            let (file, metadata) = open_checked(path, true)?;
            (file, metadata, false)
        }
        Err(error) => return Err(error),
    };
    let initial = stamp(named);
    let identity = FileIdentity::from_file(&file, &metadata);
    if stamp(&metadata) != initial || identity != named_identity {
        return Err(FileError::DestinationChanged);
    }
    let version = if readable && hash_contents {
        Version::read(&file, initial, identity)?
    } else {
        Version {
            stamp: initial,
            identity,
            digest: None,
        }
    };
    let (current, identity) = named_file(path)?;
    if !version.matches_entry(&current, identity) {
        return Err(FileError::DestinationChanged);
    }
    Ok((file, metadata, version))
}

/// Unix metadata used to detect changes before replacement.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: [i64; 2],
    mode: u32,
    owner: u32,
    group: u32,
    links: u64,
    changed: [i64; 2],
}

/// File length, timestamps and permissions available through portable metadata.
#[cfg(not(unix))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: Option<std::time::SystemTime>,
    created: Option<std::time::SystemTime>,
    read_only: bool,
}

/// Captures size, modification time, permissions, ownership, link count and ctime.
#[cfg(unix)]
fn stamp(metadata: &Metadata) -> Stamp {
    use std::os::unix::fs::MetadataExt;
    Stamp {
        size: metadata.size(),
        modified: [metadata.mtime(), metadata.mtime_nsec()],
        mode: metadata.mode(),
        owner: metadata.uid(),
        group: metadata.gid(),
        links: metadata.nlink(),
        changed: [metadata.ctime(), metadata.ctime_nsec()],
    }
}

/// Captures the portable metadata used to detect replacement conflicts.
#[cfg(not(unix))]
fn stamp(metadata: &Metadata) -> Stamp {
    Stamp {
        size: metadata.len(),
        modified: metadata.modified().ok(),
        created: metadata.created().ok(),
        read_only: metadata.permissions().readonly(),
    }
}

/// Rejects files with no write permission or that this process cannot write.
fn check_writable(path: &Path, metadata: &Metadata) -> Result<(), FileError> {
    if metadata.permissions().readonly() {
        return Err(FileError::ReadOnly);
    }
    #[cfg(unix)]
    {
        match rustix::fs::access(path, rustix::fs::Access::WRITE_OK) {
            Ok(()) => {}
            Err(rustix::io::Errno::ACCESS | rustix::io::Errno::ROFS) => {
                return Err(FileError::ReadOnly);
            }
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
    }
    #[cfg(windows)]
    match open_checked(path, true) {
        Ok(_) => {}
        Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(FileError::ReadOnly);
        }
        Err(error) => return Err(error),
    }
    #[cfg(not(any(unix, windows)))]
    let _ = path;
    Ok(())
}

/// The canonical parent of `path` joined with its name. The name itself is not
/// followed.
fn resolve(path: &Path) -> Result<PathBuf, FileError> {
    let name = path.file_name().ok_or(FileError::NotRegular)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(fs::canonicalize(parent)?.join(name))
}

/// Flushes a temporary file with the source descriptor's replacement metadata.
fn stage(
    directory: &Path,
    text: &str,
    source: &File,
    metadata: &Metadata,
) -> Result<tempfile::NamedTempFile, FileError> {
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(text.as_bytes())?;
    preserve_metadata(source, temporary.as_file(), metadata).map_err(FileError::Metadata)?;
    temporary.as_file().sync_all()?;
    Ok(temporary)
}

impl Disk {
    /// Reads `path` as [`DocumentFile::open`] does and classifies the result.
    /// Performs filesystem I/O; call it on a worker thread.
    pub fn read(path: &Path, limit: u64) -> Self {
        match DocumentFile::open(path, limit) {
            Ok(file) => Self::Present(file),
            Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::Missing
            }
            Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                let reason = error.to_string();
                match named_file(path) {
                    Ok((metadata, identity)) if metadata.is_file() => Self::ReadDenied {
                        reason,
                        metadata,
                        identity,
                    },
                    _ => Self::Unreadable(reason, None),
                }
            }
            Err(error) => Self::Unreadable(error.to_string(), FileIdentity::at(path)),
        }
    }
}

/// The last loaded or successfully saved contents of an existing file.
///
/// Share its immutable text with background tasks; keep edits and undo in the
/// editor buffer. A save advances this baseline only after replacement succeeds.
#[derive(Clone, Debug)]
pub struct DocumentFile {
    path: PathBuf,
    text: Arc<str>,
    limit: u64,
    read_only: bool,
    write_only_version: Option<Stamp>,
    search_version: Option<Stamp>,
    identity: Option<FileIdentity>,
}

/// The identity and metadata of a backing file at the time it was searched.
#[derive(Clone, Debug)]
pub struct SearchFileVersion {
    identity: Option<FileIdentity>,
    stamp: Stamp,
}

impl SearchFileVersion {
    /// Records a regular file's version without loading its contents.
    pub fn capture(path: &Path) -> Result<Self, FileError> {
        DocumentFile::workspace_parent(path)?;
        let (file, metadata) = open_regular(path)?;
        Ok(Self {
            identity: FileIdentity::from_file(&file, &metadata),
            stamp: stamp(&metadata),
        })
    }

    pub(crate) fn check(&self, path: &Path) -> Result<(), FileError> {
        DocumentFile::workspace_parent(path)?;
        let (file, metadata) = open_regular(path)?;
        check_writable(path, &metadata)?;
        if FileIdentity::from_file(&file, &metadata) != self.identity
            || stamp(&metadata) != self.stamp
        {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
}

impl DocumentFile {
    /// Checks that the parent still resolves to the path given by the caller.
    /// Returns its directory identity on Unix to detect a replaced directory.
    pub(crate) fn workspace_parent(path: &Path) -> Result<Option<FileIdentity>, FileError> {
        if resolve(path)? != path {
            return Err(FileError::Conflict);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let metadata = fs::metadata(path.parent().ok_or(FileError::NotRegular)?)?;
            Ok(Some(FileIdentity {
                volume: metadata.dev(),
                index: metadata.ino(),
            }))
        }
        #[cfg(not(unix))]
        Ok(None)
    }

    /// Captures the contents and metadata needed to restore a regular file
    /// during a workspace edit. The path must already be resolved.
    pub(crate) fn workspace_snapshot(
        path: &Path,
        limit: u64,
    ) -> Result<(Self, Arc<File>), FileError> {
        Self::snapshot(path, limit, false)
    }

    fn snapshot(path: &Path, limit: u64, for_search: bool) -> Result<(Self, Arc<File>), FileError> {
        if resolve(path)? != path {
            return Err(FileError::Conflict);
        }
        let (text, file, metadata) = read(path, limit)?;
        let identity = FileIdentity::from_file(&file, &metadata);
        let search_version = if for_search {
            let version = stamp(&metadata);
            if version != stamp(&file.metadata()?) {
                return Err(FileError::Conflict);
            }
            Some(version)
        } else {
            None
        };
        Ok((
            Self {
                path: path.to_owned(),
                text,
                limit,
                read_only: metadata.permissions().readonly(),
                write_only_version: None,
                search_version,
                identity,
            },
            Arc::new(file),
        ))
    }

    /// Checks both bytes and file identity, including for equal-length edits
    /// and replacement files with identical contents.
    pub(crate) fn check_workspace_baseline(&self) -> Result<(), FileError> {
        self.workspace_current().map(drop)
    }

    fn workspace_current(&self) -> Result<(File, Metadata), FileError> {
        if resolve(&self.path)? != self.path {
            return Err(FileError::Conflict);
        }
        let (file, metadata) = self.check_current()?;
        if FileIdentity::from_file(&file, &metadata) != self.identity
            || self
                .search_version
                .as_ref()
                .is_some_and(|version| *version != stamp(&metadata))
        {
            return Err(FileError::Conflict);
        }
        Ok((file, metadata))
    }

    /// Loads a replacement search baseline with its metadata and descriptor.
    pub(crate) fn replacement_snapshot(
        path: &Path,
        limit: u64,
    ) -> Result<(Self, Arc<File>), FileError> {
        Self::snapshot(path, limit, true)
    }

    /// Checks whether a replacement can be staged beside the file.
    pub(crate) fn check_replacement_parent(&self) -> Result<(), FileError> {
        let parent = self.path.parent().expect("a resolved file has a parent");
        check_writable(parent, &fs::metadata(parent)?)
    }

    /// Publishes a complete new document without clobbering any existing entry.
    /// When restoring or moving a file, copies metadata from its retained descriptor.
    pub(crate) fn workspace_create(
        path: &Path,
        text: Arc<str>,
        limit: u64,
        source: Option<&File>,
    ) -> Result<(Self, Arc<File>), FileError> {
        if text.len() as u64 > limit {
            return Err(FileError::TooLarge(limit));
        }
        if Self::new_path(path)? != path {
            return Err(FileError::Conflict);
        }
        let temporary = Self::workspace_stage(path, &text, source)?;
        Self::workspace_publish(path, text, limit, None, temporary)
    }

    /// Prepares a flushed file in the destination directory before publication.
    pub(crate) fn workspace_stage(
        path: &Path,
        text: &str,
        source: Option<&File>,
    ) -> Result<tempfile::NamedTempFile, FileError> {
        let directory = path.parent().expect("a resolved file has a parent");
        Self::workspace_stage_in(directory, text, source)
    }

    /// Flushes a staged workspace file in a transaction-owned directory.
    pub(crate) fn workspace_stage_in(
        directory: &Path,
        text: &str,
        source: Option<&File>,
    ) -> Result<tempfile::NamedTempFile, FileError> {
        if let Some(source) = source {
            Ok(stage(directory, text, source, &source.metadata()?)?)
        } else {
            let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
            temporary.write_all(text.as_bytes())?;
            temporary.as_file().sync_all()?;
            Ok(temporary)
        }
    }

    /// Holds a flushed copy ready for rollback before replacing or deleting this file.
    pub(crate) fn workspace_backup(&self) -> Result<tempfile::NamedTempFile, FileError> {
        let directory = self.path.parent().expect("a resolved file has a parent");
        self.workspace_backup_in(directory)
    }

    /// Holds a checked backup inside the transaction's staging directory.
    pub(crate) fn workspace_backup_in(
        &self,
        directory: &Path,
    ) -> Result<tempfile::NamedTempFile, FileError> {
        let (source, metadata) = self.workspace_current()?;
        stage(directory, &self.text, &source, &metadata)
    }

    /// Publishes a staged workspace file, rechecking an occupied destination
    /// or using exclusive publication for a vacant one.
    pub(crate) fn workspace_publish(
        path: &Path,
        text: Arc<str>,
        limit: u64,
        current: Option<&Self>,
        temporary: tempfile::NamedTempFile,
    ) -> Result<(Self, Arc<File>), FileError> {
        let published = try_file_publication(path, || {
            let result = if let Some(current) = current {
                let _checked = current.workspace_current()?;
                temporary.persist(path)
            } else {
                if Self::new_path(path)? != path {
                    return Err(FileError::Conflict);
                }
                temporary.persist_noclobber(path)
            };
            result.map_err(|error| FileError::Io(error.error))
        })
        .ok_or(FileError::Conflict)??;
        let file = Self {
            path: path.to_owned(),
            text,
            limit,
            read_only: false,
            write_only_version: None,
            search_version: None,
            identity: descriptor_identity(&published),
        };
        Ok((file, Arc::new(published)))
    }

    /// Moves the checked file into the edit's private staging slot.
    pub(crate) fn workspace_move_out(&self, slot: &Path) -> Result<(), FileError> {
        let _current = self.workspace_current()?;
        fs::rename(&self.path, slot)?;
        Ok(())
    }

    /// Restores a checked deletion from its staging directory without replacing a newer entry.
    pub(crate) fn workspace_restore_removed(&self, path: &Path) -> Result<(), FileError> {
        let _current = self.workspace_current()?;
        if Self::new_path(path)? != path {
            return Err(FileError::Conflict);
        }
        rename_without_replacing(&self.path, path)?;
        Ok(())
    }

    /// Removes the named file after checking the workspace baseline again.
    pub(crate) fn workspace_remove(&self) -> Result<(), FileError> {
        let _current = self.workspace_current()?;
        fs::remove_file(&self.path)?;
        Ok(())
    }

    /// Resolves a new file's parent and rejects every existing destination, including symlinks.
    /// Publication must still use no-clobber semantics because another process may create it.
    pub fn new_path(path: &Path) -> Result<PathBuf, FileError> {
        let path = resolve(path)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "destination already exists",
            )
            .into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(path),
            Err(error) => Err(error.into()),
        }
    }

    /// Creates an empty file at an already resolved path without replacing an entry.
    /// Rejects a changed parent resolution. Performs filesystem I/O.
    pub fn create_empty(path: &Path) -> Result<(), FileError> {
        if resolve(path)? != path {
            return Err(FileError::Conflict);
        }
        create_new_file(path, "").map(drop)
    }

    /// Moves a regular writable file, or a folder, to a path where nothing is yet.
    /// `open` are the saved baselines of the open documents among what moves. One
    /// that was replaced or modified on disk refuses the move. They come back with
    /// their new paths, in the same order.
    /// Performs filesystem I/O; call it on a worker thread.
    pub fn rename(
        source: &Path,
        destination: &Path,
        mut open: Vec<Self>,
    ) -> Result<Vec<Self>, FileError> {
        if resolve(source)? != source || resolve(destination)? != destination {
            return Err(FileError::Conflict);
        }
        let check = |path: &Path, (file, metadata): (File, Metadata)| {
            let (named, identity) = named_file(path)?;
            let same = stamp(&metadata) == stamp(&named) && descriptor_identity(&file) == identity;
            if same {
                Ok(identity)
            } else {
                Err(FileError::Conflict)
            }
        };
        if open.is_empty() && !fs::symlink_metadata(source)?.is_dir() {
            let (file, metadata) = open_regular(source)?;
            check_writable(source, &metadata)?;
            check(source, (file, metadata))?;
        }
        let mut paths = Vec::new();
        for file in &open {
            paths.push(moved_path(&file.path, source, destination).ok_or(FileError::Conflict)?);
            if check(&file.path, file.check_writable_version()?)? != file.identity {
                return Err(FileError::Conflict);
            }
        }
        rename_without_replacing(source, destination)?;
        for (file, path) in open.iter_mut().zip(paths) {
            file.path = path;
        }
        Ok(open)
    }

    /// Creates a new file without replacing any existing entry, then moves this baseline.
    /// Accepts a resolved path and rejects parent resolution changes.
    /// The original stays untouched. A failed write can leave a partial file.
    pub fn save_as(&mut self, path: &Path, text: Arc<str>) -> Result<(), FileError> {
        if text.len() as u64 > self.limit {
            return Err(FileError::TooLarge(self.limit));
        }
        let resolved = resolve(path)?;
        if resolved != path {
            return Err(FileError::Conflict);
        }
        self.identity = descriptor_identity(&create_new_file(&resolved, &text)?);
        self.path = resolved;
        self.text = text;
        self.read_only = false;
        self.write_only_version = None;
        Ok(())
    }

    /// Atomically replaces the file that `target` describes, then moves this
    /// baseline to it. Preserves the replaced file's supported metadata as [`Self::save`]
    /// does. The previous file of this baseline stays untouched unless it is
    /// the target.
    ///
    /// Rechecks the confirmed version immediately before replacing it. Writes
    /// from other processes can still race the final check, as with Save.
    pub fn overwrite(&mut self, target: &Replacement, text: Arc<str>) -> Result<(), FileError> {
        self.overwrite_before_recheck(target, text, || {})
    }

    /// Stages the write, then verifies the destination again before replacing it.
    fn overwrite_before_recheck(
        &mut self,
        target: &Replacement,
        text: Arc<str>,
        before_recheck: impl FnOnce(),
    ) -> Result<(), FileError> {
        if text.len() as u64 > self.limit {
            return Err(FileError::TooLarge(self.limit));
        }
        match resolve(&target.path) {
            Ok(path) if path == target.path => {}
            Ok(_) => return Err(FileError::DestinationChanged),
            Err(FileError::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(FileError::DestinationChanged);
            }
            Err(error) => return Err(error),
        }
        let (source, metadata) = target.unchanged()?;
        let directory = target.path.parent().expect("a resolved file has a parent");
        let temporary = stage(directory, &text, &source, &metadata)?;
        before_recheck();
        let published = try_file_publication(&target.path, || {
            target.unchanged()?;
            temporary
                .persist(&target.path)
                .map_err(|error| FileError::Io(error.error))
        })
        .ok_or(FileError::DestinationChanged)??;
        self.path = target.path.clone();
        self.text = text;
        self.read_only = false;
        let metadata = published.metadata().ok();
        self.identity = metadata
            .as_ref()
            .and_then(|metadata| FileIdentity::from_file(&published, metadata));
        self.write_only_version = metadata
            .filter(|_| target.version.digest.is_none())
            .as_ref()
            .map(stamp);
        Ok(())
    }

    /// Whether metadata still matches the file published by a write-only Save As.
    pub(crate) fn matches_write_only_version(
        &self,
        metadata: &Metadata,
        identity: Option<FileIdentity>,
    ) -> bool {
        identity == self.identity
            && self
                .write_only_version
                .as_ref()
                .is_some_and(|saved| *saved == stamp(metadata))
    }

    /// Writes `text` to a file that must not exist yet, as [`Self::save_as`] does,
    /// without any baseline. Resolves the parent directory first.
    /// A failed write can leave a partial file.
    /// Performs filesystem I/O; call it on a worker thread.
    pub fn create(path: &Path, text: &str) -> Result<(), FileError> {
        create_new_file(&resolve(path)?, text).map(drop)
    }

    /// Loads a regular UTF-8 file, resolving symlinks to a stable absolute path.
    /// Reads at most one byte beyond `limit`, including if the file grows.
    pub fn open(path: impl AsRef<Path>, limit: u64) -> Result<Self, FileError> {
        Self::open_with(path.as_ref(), limit, None)
    }

    /// Loads a workspace file against a shared read budget. Every byte read,
    /// including rejected input and the growth probe, consumes the budget.
    pub fn open_budgeted(path: &Path, limit: u64, remaining: &mut u64) -> Result<Self, FileError> {
        Self::open_with(path, limit, Some(remaining))
    }

    fn open_with(path: &Path, limit: u64, budget: Option<&mut u64>) -> Result<Self, FileError> {
        let path = fs::canonicalize(path)?;
        let (text, file, metadata) = read_with(&path, limit, budget)?;
        Ok(Self {
            path,
            text,
            limit,
            read_only: metadata.permissions().readonly(),
            write_only_version: None,
            search_version: None,
            identity: FileIdentity::from_file(&file, &metadata),
        })
    }

    /// The identity captured from the file read or published on the worker.
    pub fn file_identity(&self) -> Option<FileIdentity> {
        self.identity
    }

    /// The resolved file path. Saving through an alias updates this target.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file's permission bits forbade writing when it was loaded.
    /// Save independently checks current permissions and filesystem access.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Shares the exact loaded or saved UTF-8 contents without copying them.
    pub fn text(&self) -> Arc<str> {
        Arc::clone(&self.text)
    }

    /// Replaces the file if its contents still match this snapshot.
    ///
    /// Uses a temporary file in the same directory, flushes its contents, and
    /// copies supported permissions and Unix ownership. On Linux it also
    /// copies supported extended attributes, including access ACLs. Metadata
    /// errors other than unsupported updates abort the save. Rejects symlinks,
    /// read-only files and Unix hard links.
    ///
    /// Checks disk contents again immediately before atomic replacement. An
    /// uncooperative writer can still race that check; this is not a filesystem
    /// compare-and-swap. Callers must serialize saves for the same document.
    pub fn save(&mut self, text: Arc<str>) -> Result<(), FileError> {
        self.save_inner(text, false).map(drop)
    }

    /// Replaces a workspace document only if the checked same file is present.
    /// Returns the published descriptor so the transaction can retain its identity.
    pub(crate) fn workspace_save(&mut self, text: Arc<str>) -> Result<Arc<File>, FileError> {
        self.save_inner(text, true).map(Arc::new)
    }

    fn save_inner(&mut self, text: Arc<str>, check_identity: bool) -> Result<File, FileError> {
        if text.len() as u64 > self.limit {
            return Err(FileError::TooLarge(self.limit));
        }
        let check = |file: &Self| {
            if check_identity {
                file.workspace_current()
            } else {
                file.check_current()
            }
        };
        let (source, metadata) = check(self)?;
        if text == self.text {
            self.identity = FileIdentity::from_file(&source, &metadata);
            return Ok(source);
        }
        let directory = self.path.parent().expect("a resolved file has a parent");
        let temporary = stage(directory, &text, &source, &metadata)?;
        let published = try_file_publication(&self.path, || {
            let (_, current) = check(self)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if (
                    metadata.dev(),
                    metadata.ino(),
                    metadata.ctime(),
                    metadata.ctime_nsec(),
                ) != (
                    current.dev(),
                    current.ino(),
                    current.ctime(),
                    current.ctime_nsec(),
                ) {
                    return Err(FileError::Conflict);
                }
            }
            #[cfg(not(unix))]
            let _ = current;
            temporary
                .persist(&self.path)
                .map_err(|error| FileError::Io(error.error))
        })
        .ok_or(FileError::Conflict)??;
        self.identity = descriptor_identity(&published);
        self.text = text;
        self.write_only_version = None;
        self.search_version = None;
        Ok(published)
    }

    /// Verifies the saved text and checks that the source can be written.
    fn check_writable_version(&self) -> Result<(File, Metadata), FileError> {
        let checking_search = self.search_version.is_some();
        let limit = if checking_search {
            self.text.len() as u64
        } else {
            self.limit
        };
        let (text, file, metadata) = match read(&self.path, limit) {
            Err(FileError::TooLarge(_)) if checking_search => return Err(FileError::Conflict),
            result => result?,
        };
        if text != self.text {
            return Err(FileError::Conflict);
        }
        check_writable(&self.path, &metadata)?;
        Ok((file, metadata))
    }

    /// Verifies the saved baseline and rejects unsupported replacement targets.
    fn check_current(&self) -> Result<(File, Metadata), FileError> {
        let (file, metadata) = self.check_writable_version()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() > 1 {
                return Err(FileError::HardLinks);
            }
        }
        Ok((file, metadata))
    }
}

/// Where `path` is once `source`, a file or a folder, has moved to `destination`.
/// `None` if it does not move along.
pub fn moved_path(path: &Path, source: &Path, destination: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(source).ok()?;
    // An empty rest would add a slash at the end.
    Some(if rest.as_os_str().is_empty() {
        destination.to_owned()
    } else {
        destination.join(rest)
    })
}

/// Uses the filesystem's exclusive rename so a concurrent creator cannot be overwritten.
fn rename_without_replacing(source: &Path, destination: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, source, CWD, destination, RenameFlags::NOREPLACE).map_err(Into::into)
}

#[cfg(target_os = "linux")]
type Attributes = std::collections::BTreeMap<Vec<u8>, Vec<u8>>;

/// Reads Linux extended attributes, bounding both individual and total values.
#[cfg(target_os = "linux")]
fn attributes(file: &File) -> std::io::Result<Attributes> {
    use rustix::fs::{fgetxattr, flistxattr};
    let mut names = vec![0; 65536];
    let count = match flistxattr(file, names.as_mut_slice()) {
        Ok(count) => count,
        Err(rustix::io::Errno::NOTSUP) => return Ok(Default::default()),
        Err(error) => return Err(error.into()),
    };
    let mut attributes = Attributes::new();
    let mut total = 0;
    let mut value = vec![0; 65536];
    for name in names[..count]
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let count = fgetxattr(file, name, value.as_mut_slice())?;
        total += count;
        if total > 1024 * 1024 {
            return Err(std::io::Error::other(
                "file attributes exceed the 1 MiB limit",
            ));
        }
        attributes.insert(name.to_vec(), value[..count].to_vec());
    }
    Ok(attributes)
}

/// Copies metadata before publication; failure leaves the original file untouched.
#[cfg(target_os = "linux")]
fn preserve_metadata(source: &File, target: &File, metadata: &Metadata) -> std::io::Result<()> {
    use rustix::fs::{XattrFlags, fremovexattr, fsetxattr};
    let source_attributes = attributes(source)?;
    preserve_owner_and_permissions(target, metadata)?;
    let target_attributes = attributes(target)?;
    for name in target_attributes.keys() {
        if !source_attributes.contains_key(name) {
            update_metadata(|| fremovexattr(target, name.as_slice()).map_err(Into::into))?;
        }
    }
    for (name, value) in source_attributes {
        if target_attributes.get(&name) != Some(&value) {
            update_metadata(|| {
                fsetxattr(target, name.as_slice(), &value, XattrFlags::empty()).map_err(Into::into)
            })?;
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn preserve_metadata(_: &File, target: &File, metadata: &Metadata) -> std::io::Result<()> {
    preserve_owner_and_permissions(target, metadata)
}

/// Sets Unix ownership first because changing it can clear permission bits.
fn preserve_owner_and_permissions(target: &File, metadata: &Metadata) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::fs::{Gid, Uid, fchown};
        use std::os::unix::fs::MetadataExt;
        let current = target.metadata()?;
        let uid = (metadata.uid() != current.uid()).then(|| Uid::from_raw(metadata.uid()));
        let gid = (metadata.gid() != current.gid()).then(|| Gid::from_raw(metadata.gid()));
        if uid.is_some() || gid.is_some() {
            update_metadata(|| fchown(target, uid, gid).map_err(Into::into))?;
        }
    }
    if target.metadata()?.permissions() != metadata.permissions() {
        update_metadata(|| target.set_permissions(metadata.permissions()))?;
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    // Inject a single syscall result without affecting other tests or updates.
    static NEXT_METADATA_ERROR: std::cell::Cell<Option<std::io::Error>> = const { std::cell::Cell::new(None) };
}

/// Skips a single metadata update when the filesystem explicitly lacks support.
fn update_metadata(update: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    #[cfg(all(test, target_os = "linux"))]
    let update = || NEXT_METADATA_ERROR.take().map_or_else(update, Err);

    let Err(error) = update() else {
        return Ok(());
    };
    let unsupported = error.kind() == std::io::ErrorKind::Unsupported;
    #[cfg(windows)]
    let unsupported = {
        const ERROR_NOT_SUPPORTED: i32 = 50;
        const ERROR_CALL_NOT_IMPLEMENTED: i32 = 120;
        unsupported
            || matches!(
                error.raw_os_error(),
                Some(ERROR_NOT_SUPPORTED | ERROR_CALL_NOT_IMPLEMENTED)
            )
    };
    if unsupported { Ok(()) } else { Err(error) }
}

/// Classifies an entry without reading it.
fn require_regular(metadata: &Metadata) -> Result<(), FileError> {
    if metadata.is_symlink() {
        Err(FileError::SymbolicLink)
    } else if metadata.is_dir() {
        Err(FileError::Directory)
    } else if !metadata.is_file() {
        Err(FileError::NotRegular)
    } else {
        Ok(())
    }
}

/// Refuses special entries before opening, then checks the opened descriptor
/// because the name may have changed in the meantime.
fn open_regular(path: &Path) -> Result<(File, Metadata), FileError> {
    require_regular(&fs::symlink_metadata(path)?)?;
    open_checked(path, false)
}

fn descriptor_identity(file: &File) -> Option<FileIdentity> {
    FileIdentity::from_file(file, &file.metadata().ok()?)
}

#[cfg(windows)]
fn windows_open_options() -> fs::OpenOptions {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut options = fs::OpenOptions::new();
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    options.custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS);
    options
}

/// Opens and checks the descriptor. On Unix the open cannot follow a final
/// symlink or wait for a FIFO writer.
fn open_checked(path: &Path, write_only: bool) -> Result<(File, Metadata), FileError> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        let access = if write_only {
            OFlags::WRONLY
        } else {
            OFlags::RDONLY
        };
        match open(
            path,
            access | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(descriptor) => File::from(descriptor),
            Err(rustix::io::Errno::LOOP) => return Err(FileError::SymbolicLink),
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
    };
    #[cfg(windows)]
    let file = windows_open_options()
        .read(!write_only)
        .write(write_only)
        .open(path)?;
    #[cfg(not(any(unix, windows)))]
    let file = fs::OpenOptions::new()
        .read(!write_only)
        .write(write_only)
        .open(path)?;
    let metadata = file.metadata()?;
    require_regular(&metadata)?;
    Ok((file, metadata))
}

/// Reads bounded UTF-8 and keeps the descriptor for a subsequent metadata copy.
fn read(path: &Path, limit: u64) -> Result<(Arc<str>, File, Metadata), FileError> {
    read_with(path, limit, None)
}

fn read_with(
    path: &Path,
    limit: u64,
    budget: Option<&mut u64>,
) -> Result<(Arc<str>, File, Metadata), FileError> {
    let (bytes, file, metadata) = read_bytes(path, limit, budget)?;
    let text = String::from_utf8(bytes).map_err(|_| FileError::InvalidUtf8)?;
    Ok((Arc::from(text), file, metadata))
}

/// Reads at most `limit` bytes and what is left of the `budget`, from which it takes
/// what was read.
fn read_bytes(
    path: &Path,
    limit: u64,
    budget: Option<&mut u64>,
) -> Result<(Vec<u8>, File, Metadata), FileError> {
    let (file, metadata) = open_regular(path).map_err(|error| match error {
        FileError::Directory | FileError::SymbolicLink => FileError::NotRegular,
        other => other,
    })?;
    let limit = if let Some(remaining) = budget.as_ref() {
        // Leave room for the byte that detects growth or a misleading size.
        if **remaining == 0 {
            return Err(FileError::TooLarge(0));
        }
        limit.min(**remaining - 1)
    } else {
        limit
    };
    if metadata.len() > limit {
        return Err(FileError::TooLarge(limit));
    }
    let mut bytes = Vec::new();
    let result = (&file)
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes);
    if let Some(remaining) = budget {
        *remaining -= bytes.len() as u64;
    }
    result?;
    if bytes.len() as u64 > limit {
        return Err(FileError::TooLarge(limit));
    }
    Ok((bytes, file, metadata))
}

/// The SHA-256 of `text`, in lowercase hex. Equal digests mean equal text.
pub fn digest(text: &Rope) -> String {
    let mut hasher = Sha256::new();
    for chunk in text.chunks() {
        hasher.update(chunk.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

#[cfg(all(test, any(unix, windows)))]
#[test]
fn metadata_only_confirmation_rejects_a_distinct_file_with_matching_times() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.rs");
    let target = directory.path().join("target.rs");
    let incoming = directory.path().join("incoming.rs");
    let sibling = directory.path().join("confirmed.rs");
    fs::write(&original, "original").unwrap();
    fs::write(&target, "confirmed").unwrap();
    fs::write(&incoming, "different").unwrap();
    fs::hard_link(&target, &sibling).unwrap();

    let mut document = DocumentFile::open(&original, 64).unwrap();
    let Replacement { path, mut version } = match Destination::inspect(&target).unwrap() {
        Destination::Existing(target) => target,
        Destination::New(_) => panic!("expected an existing file"),
    };
    let before = fs::metadata(&path).unwrap();
    let replacement = fs::OpenOptions::new().write(true).open(&incoming).unwrap();
    replacement.set_permissions(before.permissions()).unwrap();
    let times = fs::FileTimes::new().set_modified(before.modified().unwrap());
    #[cfg(windows)]
    let times = {
        use std::os::windows::fs::FileTimesExt as _;
        times.set_created(before.created().unwrap())
    };
    replacement.set_times(times).unwrap();
    let replacement_metadata = replacement.metadata().unwrap();
    let identity = FileIdentity::from_file(&replacement, &replacement_metadata);
    drop(replacement);
    assert_eq!(replacement_metadata.len(), before.len());
    assert_eq!(
        replacement_metadata.modified().unwrap(),
        before.modified().unwrap()
    );
    assert_eq!(
        replacement_metadata.permissions().readonly(),
        before.permissions().readonly()
    );
    #[cfg(windows)]
    assert_eq!(stamp(&replacement_metadata), version.stamp);
    assert!(identity.is_some());
    assert_ne!(identity, version.identity);
    version.digest = None;
    // Equal metadata alone is insufficient, even when no contents were hashed.
    assert!(!version.matches_entry(&before, identity));
    assert!(version.matches_entry(&before, version.identity));

    let confirmed = Replacement { path, version };
    let renamed = || {
        tempfile::TempPath::try_from_path(&incoming)
            .unwrap()
            .persist(&target)
            .unwrap()
    };
    assert!(matches!(
        document.overwrite_before_recheck(&confirmed, "edited".into(), renamed),
        Err(FileError::DestinationChanged)
    ));
    assert_eq!(fs::read_to_string(target).unwrap(), "different");
    assert_eq!(fs::read_to_string(sibling).unwrap(), "confirmed");
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
    assert_eq!(document.path(), original.canonicalize().unwrap());
    assert_eq!(&*document.text(), "original");
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn overwrite_fixture() -> (tempfile::TempDir, DocumentFile, Replacement) {
        use rustix::fs::{XattrFlags, fsetxattr};
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original.rs");
        let target = directory.path().join("target.rs");
        fs::write(&original, "original").unwrap();
        fs::write(&target, "confirmed").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let file = File::open(&target).unwrap();
        fsetxattr(&file, "user.retrowork", b"retained", XattrFlags::empty()).unwrap();
        let document = DocumentFile::open(&original, 64).unwrap();
        let Destination::Existing(replacement) = Destination::inspect(&target).unwrap() else {
            panic!("expected a replacement");
        };
        (directory, document, replacement)
    }

    #[test]
    fn overwrite_skips_unsupported_permissions_and_copies_supported_attributes() {
        use std::os::unix::fs::PermissionsExt;

        let (directory, mut document, target) = overwrite_fixture();
        let original = document.path().to_owned();
        NEXT_METADATA_ERROR.set(Some(rustix::io::Errno::NOTSUP.into()));
        document.overwrite(&target, "edited".into()).unwrap();
        assert!(NEXT_METADATA_ERROR.take().is_none());

        assert_eq!(fs::read_to_string(&original).unwrap(), "original");
        assert_eq!(fs::read_to_string(target.path()).unwrap(), "edited");
        let published = File::open(target.path()).unwrap();
        assert_ne!(
            published.metadata().unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            attributes(&published).unwrap()[b"user.retrowork".as_slice()],
            b"retained"
        );
        assert_eq!(document.path(), target.path());
        assert_eq!(&*document.text(), "edited");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn overwrite_aborts_and_cleans_up_on_other_metadata_errors() {
        use rustix::io::Errno;

        let (directory, mut document, target) = overwrite_fixture();
        let original = document.path().to_owned();
        for errno in [Errno::ACCESS, Errno::INVAL, Errno::IO] {
            NEXT_METADATA_ERROR.set(Some(errno.into()));
            let result = document.overwrite(&target, "edited".into());
            assert!(matches!(result, Err(FileError::Metadata(error))
                if error.raw_os_error() == Some(errno.raw_os_error())));
            assert!(NEXT_METADATA_ERROR.take().is_none());
            assert_eq!(fs::read_to_string(&original).unwrap(), "original");
            assert_eq!(fs::read_to_string(target.path()).unwrap(), "confirmed");
            assert_eq!(document.path(), original);
            assert_eq!(&*document.text(), "original");
            assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn an_unreadable_target_is_replaced_only_if_its_metadata_still_matches() {
        use std::os::unix::fs::PermissionsExt;

        if rustix::process::geteuid().is_root() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original.rs");
        let target = directory.path().join("target.rs");
        fs::write(&original, "original").unwrap();
        fs::write(&target, "confirmed").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o200)).unwrap();
        assert_eq!(
            File::open(&target).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let mut document = DocumentFile::open(&original, 64).unwrap();
        let Destination::Existing(replacement) = Destination::inspect(&target).unwrap() else {
            panic!("expected a replacement");
        };
        assert_eq!(replacement.version.digest, None);

        let result = document.overwrite_before_recheck(&replacement, "edited".into(), || {
            fs::write(&target, "external edit").unwrap();
        });
        assert!(matches!(result, Err(FileError::DestinationChanged)));
        assert_eq!(document.path(), original);
        assert_eq!(fs::metadata(&target).unwrap().len(), 13);

        let Destination::Existing(replacement) = Destination::inspect(&target).unwrap() else {
            panic!("expected a replacement");
        };
        document.overwrite(&replacement, "edited".into()).unwrap();
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o200
        );
        let Disk::ReadDenied {
            metadata, identity, ..
        } = Disk::read(&target, 64)
        else {
            panic!("expected a write-only file");
        };
        assert!(document.matches_write_only_version(&metadata, identity));
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "edited");
        assert_eq!(fs::read_to_string(&original).unwrap(), "original");
    }

    #[test]
    fn staging_preserves_group_and_mode() {
        use rustix::{
            fs::fchown,
            process::{getegid, getgroups},
        };
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let directory = tempfile::tempdir().unwrap();
        let source = tempfile::tempfile_in(directory.path()).unwrap();
        for group in getgroups()
            .unwrap()
            .into_iter()
            .filter(|group| *group != getegid())
        {
            match fchown(&source, None, Some(group)) {
                Ok(()) => break,
                // An unmapped supplementary group cannot be assigned in a user namespace.
                Err(rustix::io::Errno::INVAL) => {}
                Err(error) => panic!("cannot set the test file's group: {error}"),
            }
        }
        source
            .set_permissions(fs::Permissions::from_mode(0o2750))
            .unwrap();
        let metadata = source.metadata().unwrap();
        let staged = stage(directory.path(), "edited", &source, &metadata).unwrap();
        let actual = staged.as_file().metadata().unwrap();
        assert_eq!(
            (actual.uid(), actual.gid(), actual.mode()),
            (metadata.uid(), metadata.gid(), metadata.mode())
        );
    }

    #[test]
    fn staging_cleans_up_if_ownership_cannot_be_preserved() {
        use std::os::unix::fs::MetadataExt;

        let source = File::open("/etc/passwd").unwrap();
        let metadata = source.metadata().unwrap();
        let user = rustix::process::geteuid();
        if user.is_root() || user.as_raw() == metadata.uid() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let result = stage(directory.path(), "edited", &source, &metadata);
        assert!(
            matches!(result, Err(FileError::Metadata(error)) if matches!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::InvalidInput
            ))
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_file_substituted_after_staging_is_not_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original.rs");
        let target = directory.path().join("target.rs");
        let incoming = directory.path().join("incoming.rs");
        fs::write(&original, "original").unwrap();
        fs::write(&target, "confirmed").unwrap();
        fs::write(&incoming, "external").unwrap();
        let mut document = DocumentFile::open(&original, 64).unwrap();
        let Destination::Existing(replacement) = Destination::inspect(&target).unwrap() else {
            panic!("expected a replacement");
        };

        let result = document.overwrite_before_recheck(&replacement, "edited".into(), || {
            fs::rename(&incoming, &target).unwrap();
        });

        assert!(matches!(result, Err(FileError::DestinationChanged)));
        assert_eq!(fs::read_to_string(&target).unwrap(), "external");
        assert_eq!(fs::read_to_string(&original).unwrap(), "original");
        assert_eq!(document.path(), original);
        assert_eq!(&*document.text(), "original");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn an_edit_beyond_four_mib_is_detected_even_if_mtime_matches() {
        use std::os::unix::fs::FileExt;

        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original.rs");
        let target = directory.path().join("target");
        fs::write(&original, "original").unwrap();
        let external = File::create(&target).unwrap();
        let offset = 4 * 1024 * 1024 + 1;
        external.set_len(offset + 1).unwrap();
        let before = external.metadata().unwrap();
        let mut document = DocumentFile::open(&original, 64).unwrap();
        let Destination::Existing(replacement) = Destination::inspect(&target).unwrap() else {
            panic!("expected a replacement");
        };

        let result = document.overwrite_before_recheck(&replacement, "edited".into(), || {
            external.write_all_at(b"X", offset).unwrap();
            external
                .set_times(fs::FileTimes::new().set_modified(before.modified().unwrap()))
                .unwrap();
            let (file, metadata) = open_regular(&target).unwrap();
            assert_eq!(metadata.modified().unwrap(), before.modified().unwrap());
            let modified = Version::read(
                &file,
                stamp(&metadata),
                FileIdentity::from_file(&file, &metadata),
            )
            .unwrap();
            assert_ne!(modified.digest, replacement.version.digest);
        });

        assert!(matches!(result, Err(FileError::DestinationChanged)));
        let restored = File::open(&target).unwrap();
        let mut byte = [0];
        restored.read_exact_at(&mut byte, offset).unwrap();
        assert_eq!(&byte, b"X");
        assert_eq!(restored.metadata().unwrap().len(), offset + 1);
        assert_eq!(fs::read_to_string(&original).unwrap(), "original");
        assert_eq!(document.path(), original);
        assert_eq!(&*document.text(), "original");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn small_attributes_retain_only_their_value_bytes() {
        use rustix::fs::{XattrFlags, fsetxattr};

        let file = tempfile::tempfile().unwrap();
        for (name, value) in [("user.empty", &b""[..]), ("user.small", &b"small"[..])] {
            fsetxattr(&file, name, value, XattrFlags::empty()).unwrap();
        }

        let stored = attributes(&file).unwrap();
        for (name, value) in [
            (b"user.empty".as_slice(), &b""[..]),
            (b"user.small", &b"small"[..]),
        ] {
            assert_eq!(stored[name], value);
            assert_eq!(stored[name].capacity(), value.len());
        }
    }

    #[test]
    fn the_descriptor_check_rejects_a_substituted_fifo_without_waiting() {
        use rustix::fs::{CWD, Mode, mkfifoat};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("target");
        fs::write(&path, "regular").unwrap();
        require_regular(&fs::symlink_metadata(&path).unwrap()).unwrap();
        fs::remove_file(&path).unwrap();
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();

        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || send.send(open_checked(&path, false)).unwrap());
        let result = receive
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("opening a FIFO must not wait for a writer");
        worker.join().unwrap();
        assert!(matches!(result, Err(FileError::NotRegular)));
    }

    #[test]
    fn the_descriptor_check_rejects_a_substituted_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original");
        let path = directory.path().join("target");
        fs::write(&original, "original").unwrap();
        fs::write(&path, "regular").unwrap();
        require_regular(&fs::symlink_metadata(&path).unwrap()).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&original, &path).unwrap();

        assert!(matches!(
            open_checked(&path, false),
            Err(FileError::SymbolicLink)
        ));
    }
}
