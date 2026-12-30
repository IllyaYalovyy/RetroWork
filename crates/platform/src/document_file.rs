//! Bounded UTF-8 file snapshots and conflict-checked replacement.
//!
//! These functions may wait for a disk or a network, so works call them beside the
//! files. Snapshots preserve BOMs and line endings without interpreting them.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{ErrorKind, Read as _, Write as _},
    ops::Deref,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, TryLockError, Weak},
};

pub use retrowork_host::files::Identity as FileIdentity;
use retrowork_host::files::{Attributes, File, Files, Metadata, Open, TemporaryFile};
use ropey::Rope;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::words::size;

mod new_file;
mod save;
mod view;

pub use new_file::{CreateFile, EnsureFile, FindNewPath};
pub use save::{SaveError, SaveFile};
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
pub fn identity(files: &Files, path: &Path) -> PathBuf {
    if let Ok(resolved) = files.canonicalize(path) {
        return resolved;
    }
    let resolved = path.file_name().and_then(|name| {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        let parent = files.canonicalize(parent.unwrap_or(Path::new("."))).ok()?;
        Some(parent.join(name))
    });
    resolved.unwrap_or_else(|| path.to_path_buf())
}

/// Runs the final version check and replacement exclusively for this path.
/// Returns `None` if another workbench writer is publishing it. Stage and
/// flush the replacement first. Other processes can still change the file.
pub fn try_file_publication<T>(
    files: &Files,
    path: &Path,
    publish: impl FnOnce() -> T,
) -> Option<T> {
    /// The writers by the folder of their file and its name there.
    type Writers = BTreeMap<(FileIdentity, OsString), Weak<Mutex<()>>>;
    static WRITERS: Mutex<Writers> = Mutex::new(BTreeMap::new());
    let path = identity(files, path);
    let folder = path.parent().and_then(|folder| files.metadata(folder).ok());
    let (Some(folder), Some(name)) = (folder, path.file_name()) else {
        // Nothing can be published there, and `publish` can say why.
        return Some(publish());
    };
    let key = (folder.identity, name.to_owned());
    let writer = {
        let mut writers = WRITERS.lock().unwrap();
        writers.retain(|_, writer| writer.strong_count() > 0);
        let entry = writers.entry(key).or_default();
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

/// Which regular file is at `path` itself, if there is one.
pub fn file_identity(files: &Files, path: &Path) -> Option<FileIdentity> {
    files.symlink_metadata(path).ok().and_then(regular_identity)
}

/// Which file `metadata` describes, if it is a regular one.
fn regular_identity(metadata: Metadata) -> Option<FileIdentity> {
    metadata.is_file().then_some(metadata.identity)
}

/// What one bounded read found at a document's path.
#[derive(Debug, Serialize, Deserialize)]
pub enum Disk {
    /// The file still has the text that was known before.
    Same(Baseline),
    /// The file with another text.
    Present(DocumentFile),
    /// Nothing exists at the path any more.
    Missing,
    /// A regular file whose contents could not be read due to permissions.
    ReadDenied {
        /// Why the file could not be read.
        reason: String,
        /// What could be learned about the file without reading it.
        metadata: Metadata,
    },
    /// Something exists that cannot be a document: the reason is for display.
    Unreadable(String, Option<FileIdentity>),
}

/// The SHA-256 of a text. Equal digests mean equal text.
pub type Digest = [u8; 32];

/// Exclusively creates the resolved path, writes its contents and flushes them.
/// Leaves the new entry in place on a write error, since the name may already
/// identify a different file by the time cleanup runs.
fn create_new_file(files: &Files, path: &Path, text: &str) -> Result<File, FileError> {
    let mut file = files.open_with(path, Open::new_file())?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync())
        .map_err(FileError::WriteNew)?;
    Ok(file)
}

/// What a Save As destination holds, with its path resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    pub fn inspect(files: &Files, path: &Path) -> Result<Self, FileError> {
        let path = resolve(files, path)?;
        let metadata = match files.symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::New(path)),
            Err(error) => return Err(error.into()),
        };
        require_regular(&metadata)?;
        let (_, version) = inspect_existing(files, &path, metadata, true)?;
        Ok(Self::Existing(Replacement { path, version }))
    }

    /// The inspected identity of an existing file.
    pub fn file_identity(&self) -> Option<FileIdentity> {
        match self {
            Self::New(_) => None,
            Self::Existing(target) => Some(target.version.metadata.identity),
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    fn unchanged(&self, files: &Files) -> Result<File, FileError> {
        let metadata = match files.symlink_metadata(&self.path) {
            Ok(metadata) if metadata == self.version.metadata => metadata,
            Err(error)
                if !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Err(error.into());
            }
            _ => return Err(FileError::DestinationChanged),
        };
        let hashes = self.version.digest.is_some();
        let (file, current) = match inspect_existing(files, &self.path, metadata, hashes) {
            Err(_) if !names(files, &self.path, &self.version.metadata) => {
                return Err(FileError::DestinationChanged);
            }
            inspected => inspected?,
        };
        if current != self.version {
            return Err(FileError::DestinationChanged);
        }
        Ok(file)
    }
}

/// Identifies one state of a file: what the system knows about it, and a digest
/// when the file can be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Version {
    metadata: Metadata,
    digest: Option<Digest>,
}

impl Version {
    /// Hashes a freshly opened file up to its recorded size and checks that
    /// nothing is known to have changed after the read.
    fn read(file: &File, metadata: Metadata) -> Result<Self, FileError> {
        let mut digest: Sha256 = sha2::Digest::new();
        let mut file = file.clone();
        if std::io::copy(&mut (&mut file).take(metadata.size), &mut digest)? != metadata.size
            || file.read(&mut [0])? != 0
            || file.metadata()? != metadata
        {
            return Err(FileError::DestinationChanged);
        }
        Ok(Self {
            metadata,
            digest: Some(sha2::Digest::finalize(digest).into()),
        })
    }
}

/// Whether `path` itself still is the file that `metadata` describes, unchanged.
fn names(files: &Files, path: &Path, metadata: &Metadata) -> bool {
    (files.symlink_metadata(path)).is_ok_and(|found| found == *metadata)
}

/// Opens a writable target without truncating it. A file that can only be
/// written still gives checked metadata and lets staging preserve its attributes.
fn inspect_existing(
    files: &Files,
    path: &Path,
    named: Metadata,
    hash_contents: bool,
) -> Result<(File, Version), FileError> {
    check_writable(files, path, &named)?;
    let (file, metadata, readable) = match open_checked(files, path, Open::read()) {
        Ok((file, metadata)) => (file, metadata, true),
        Err(FileError::Io(error)) if error.kind() == ErrorKind::PermissionDenied => {
            let (file, metadata) = open_checked(files, path, Open::change().without_reading())?;
            (file, metadata, false)
        }
        Err(error) => return Err(error),
    };
    if metadata != named {
        return Err(FileError::DestinationChanged);
    }
    let version = if readable && hash_contents {
        Version::read(&file, metadata)?
    } else {
        Version {
            metadata,
            digest: None,
        }
    };
    if names(files, path, &metadata) {
        Ok((file, version))
    } else {
        Err(FileError::DestinationChanged)
    }
}

/// Rejects files with no write permission or that this user cannot write.
fn check_writable(files: &Files, path: &Path, metadata: &Metadata) -> Result<(), FileError> {
    if is_read_only(metadata) {
        return Err(FileError::ReadOnly);
    }
    files
        .check_writable(path)
        .map_err(|error| match error.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => FileError::ReadOnly,
            _ => error.into(),
        })
}

/// Whether nobody may write the file.
fn is_read_only(metadata: &Metadata) -> bool {
    metadata.mode & 0o222 == 0
}

/// The canonical parent of `path` joined with its name. The name itself is not
/// followed.
fn resolve(files: &Files, path: &Path) -> Result<PathBuf, FileError> {
    let name = path.file_name().ok_or(FileError::NotRegular)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(files.canonicalize(parent)?.join(name))
}

/// Flushes a temporary file that has the text and the properties. Without any it has
/// those of a new file.
pub(crate) fn stage(
    files: &Files,
    directory: &Path,
    text: &str,
    properties: Option<&Properties>,
) -> Result<TemporaryFile, FileError> {
    let make = match properties {
        Some(_) => TemporaryFile::new,
        None => TemporaryFile::with_usual_rights,
    };
    let mut temporary = make(files, directory, ".tmp")?;
    let file = temporary.file_mut();
    file.write_all(text.as_bytes())?;
    if let Some(properties) = properties {
        properties.give(file).map_err(FileError::Metadata)?;
    }
    file.sync()?;
    Ok(temporary)
}

/// What a file has besides its contents, to give to the one that replaces it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Properties {
    /// The permission bits.
    pub mode: u32,
    owner: u32,
    group: u32,
    #[serde(with = "pairs")]
    attributes: Attributes,
}

/// Writes attributes one after the other, as JSON takes no names that are bytes.
mod pairs {
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_bytes::{ByteBuf, Bytes};

    use super::Attributes;

    pub fn serialize<S: Serializer>(attributes: &Attributes, to: S) -> Result<S::Ok, S::Error> {
        to.collect_seq(
            (attributes.iter()).map(|(name, value)| (Bytes::new(name), Bytes::new(value))),
        )
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Attributes, D::Error> {
        let pairs: Vec<(ByteBuf, ByteBuf)> = Vec::deserialize(from)?;
        let bytes = |(name, value): (ByteBuf, ByteBuf)| (name.into_vec(), value.into_vec());
        Ok(pairs.into_iter().map(bytes).collect())
    }
}

impl Properties {
    /// Reads the properties of an open file.
    pub fn of(file: &File) -> std::io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            mode: metadata.mode,
            owner: metadata.owner,
            group: metadata.group,
            attributes: file.attributes()?,
        })
    }

    /// Gives them to another file, except for those that its file system does
    /// not support.
    fn give(&self, file: &File) -> std::io::Result<()> {
        let current = Self::of(file)?;
        let owner = (self.owner != current.owner).then_some(self.owner);
        let group = (self.group != current.group).then_some(self.group);
        // First, as changing the owner can clear permission bits.
        if owner.is_some() || group.is_some() {
            if_supported(file.set_owner(owner, group))?;
        }
        if file.metadata()?.mode != self.mode {
            if_supported(file.set_mode(self.mode))?;
        }
        let present = file.attributes()?;
        for name in (present.keys()).filter(|name| !self.attributes.contains_key(*name)) {
            if_supported(file.set_attribute(name, None))?;
        }
        for (name, value) in &self.attributes {
            if present.get(name) != Some(value) {
                if_supported(file.set_attribute(name, Some(value)))?;
            }
        }
        Ok(())
    }
}

/// Passes over an update that the file system does not support.
fn if_supported(updated: std::io::Result<()>) -> std::io::Result<()> {
    match updated {
        Err(error) if error.kind() == ErrorKind::Unsupported => Ok(()),
        updated => updated,
    }
}

impl Disk {
    /// Reads `path` as [`DocumentFile::open`] does and classifies the result. The
    /// text comes along unless it has the digest `known`.
    pub fn read(files: &Files, path: &Path, limit: u64, known: Option<&Digest>) -> Self {
        match DocumentFile::open(files, path, limit) {
            Ok(file) if known == Some(&file.digest) => Self::Same(file.baseline),
            Ok(file) => Self::Present(file),
            Err(FileError::Io(error)) if error.kind() == ErrorKind::NotFound => Self::Missing,
            Err(FileError::Io(error)) if error.kind() == ErrorKind::PermissionDenied => {
                let reason = error.to_string();
                match files.symlink_metadata(path) {
                    Ok(metadata) if metadata.is_file() => Self::ReadDenied { reason, metadata },
                    _ => Self::Unreadable(reason, None),
                }
            }
            Err(error) => Self::Unreadable(error.to_string(), file_identity(files, path)),
        }
    }
}

/// What is known about a file since it was last read or saved.
///
/// It tells whether the file still has the same text, but does not hold that. A save
/// advances it only after the replacement succeeded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    path: PathBuf,
    digest: Digest,
    /// The bytes of the text.
    length: u64,
    /// The bytes that a text may have.
    limit: u64,
    read_only: bool,
    write_only_version: Option<Metadata>,
    search_version: Option<Metadata>,
    identity: FileIdentity,
}

/// A text file as it was last read or saved.
///
/// Keep edits and undo in the editor's buffer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DocumentFile {
    baseline: Baseline,
    text: Arc<str>,
}

impl Deref for DocumentFile {
    type Target = Baseline;

    fn deref(&self) -> &Baseline {
        &self.baseline
    }
}

/// What the system knew about a file when it was searched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFileVersion(Metadata);

impl SearchFileVersion {
    /// Records a regular file's version without loading its contents.
    pub fn capture(files: &Files, path: &Path) -> Result<Self, FileError> {
        checked_parent(files, path)?;
        Ok(Self(open_regular(files, path)?.1))
    }

    pub(crate) fn check(self, files: &Files, path: &Path) -> Result<(), FileError> {
        checked_parent(files, path)?;
        let (_, metadata) = open_regular(files, path)?;
        check_writable(files, path, &metadata)?;
        if metadata != self.0 {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
}

/// Checks that the parent still resolves to the path given by the caller. Returns
/// which folder it is, to detect one that was replaced.
pub(crate) fn checked_parent(files: &Files, path: &Path) -> Result<FileIdentity, FileError> {
    if resolve(files, path)? != path {
        return Err(FileError::Conflict);
    }
    let parent = path.parent().ok_or(FileError::NotRegular)?;
    Ok(files.metadata(parent)?.identity)
}

/// Resolves a new file's parent and rejects every existing destination, including
/// symlinks. Publication must still use no-clobber semantics because another process
/// may create it.
pub fn new_path(files: &Files, path: &Path) -> Result<PathBuf, FileError> {
    let path = resolve(files, path)?;
    match files.symlink_metadata(&path) {
        Ok(_) => {
            Err(std::io::Error::new(ErrorKind::AlreadyExists, "destination already exists").into())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(path),
        Err(error) => Err(error.into()),
    }
}

/// Makes a file that must not exist yet, with all of `text` or not at all. Resolves the
/// parent directory first.
pub fn create(files: &Files, path: &Path, text: &str) -> Result<(), FileError> {
    let path = new_path(files, path)?;
    let staged = stage_beside(files, &path, text, None)?;
    publish_new(files, &path, staged)
}

/// Lets a staged file take a path where nothing is yet.
pub(crate) fn publish_new(
    files: &Files,
    path: &Path,
    staged: TemporaryFile,
) -> Result<(), FileError> {
    try_file_publication(files, path, || {
        if new_path(files, path)? != path {
            return Err(FileError::Conflict);
        }
        staged.publish(path)?;
        Ok(())
    })
    .ok_or(FileError::Conflict)?
}

/// Moves a regular writable file, or a folder, to a path where nothing is yet.
/// `open` are the saved baselines of the open documents among what moves. One
/// that was replaced or modified on disk refuses the move. They come back with
/// their new paths, in the same order.
pub fn rename(
    files: &Files,
    source: &Path,
    destination: &Path,
    mut open: Vec<Baseline>,
) -> Result<Vec<Baseline>, FileError> {
    if resolve(files, source)? != source || resolve(files, destination)? != destination {
        return Err(FileError::Conflict);
    }
    if open.is_empty() && !files.symlink_metadata(source)?.is_dir() {
        let (_, metadata) = open_regular(files, source)?;
        check_writable(files, source, &metadata)?;
        if !names(files, source, &metadata) {
            return Err(FileError::Conflict);
        }
    }
    let mut paths = Vec::new();
    for file in &open {
        paths.push(moved_path(&file.path, source, destination).ok_or(FileError::Conflict)?);
        let (_, _, metadata) = file.check_writable_version(files)?;
        if metadata.identity != file.identity || !names(files, &file.path, &metadata) {
            return Err(FileError::Conflict);
        }
    }
    files.rename_new(source, destination)?;
    for (file, path) in open.iter_mut().zip(paths) {
        file.path = path;
    }
    Ok(open)
}

/// Flushes a text into a file beside `path`, before it is published there.
fn stage_beside(
    files: &Files,
    path: &Path,
    text: &str,
    properties: Option<&Properties>,
) -> Result<TemporaryFile, FileError> {
    let directory = path.parent().expect("a resolved file has a parent");
    stage(files, directory, text, properties)
}

impl Baseline {
    /// What is known of a text that was just read or written.
    fn of(path: PathBuf, text: &str, limit: u64, metadata: &Metadata) -> Self {
        Self {
            path,
            digest: digest_of(text),
            length: text.len() as u64,
            limit,
            read_only: is_read_only(metadata),
            write_only_version: None,
            search_version: None,
            identity: metadata.identity,
        }
    }

    /// The resolved file path. Saving through an alias updates this target.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Which file was read or published.
    pub fn file_identity(&self) -> FileIdentity {
        self.identity
    }

    /// Tells the text from others.
    pub fn digest(&self) -> &Digest {
        &self.digest
    }

    /// The bytes that a text may have here.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// Whether the file's permission bits forbade writing when it was loaded.
    /// Save independently checks current permissions and filesystem access.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Whether metadata still matches the file published by a write-only Save As.
    #[cfg(feature = "window")]
    pub(crate) fn matches_write_only_version(&self, metadata: &Metadata) -> bool {
        (self.write_only_version).is_some_and(|saved| saved == *metadata)
    }

    /// Replaces the file if its contents still match this baseline.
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
    pub fn save(&mut self, files: &Files, text: &str) -> Result<(), FileError> {
        self.check_length(text)?;
        let (_, source, metadata) = self.check_current(files)?;
        let digest = digest_of(text);
        if digest == self.digest {
            self.identity = metadata.identity;
            return Ok(());
        }
        let properties = Properties::of(&source).map_err(FileError::Metadata)?;
        let temporary = stage_beside(files, &self.path, text, Some(&properties))?;
        let published = try_file_publication(files, &self.path, || {
            let (_, _, current) = self.check_current(files)?;
            if (current.identity, current.changed) != (metadata.identity, metadata.changed) {
                return Err(FileError::Conflict);
            }
            Ok(temporary.replace(&self.path)?)
        })
        .ok_or(FileError::Conflict)??;
        self.identity = published.metadata()?.identity;
        self.digest = digest;
        self.length = text.len() as u64;
        self.write_only_version = None;
        self.search_version = None;
        Ok(())
    }

    /// Creates a new file without replacing any existing entry, then moves this baseline.
    /// Accepts a resolved path and rejects parent resolution changes.
    /// The original stays untouched. A failed write can leave a partial file.
    pub fn save_as(&mut self, files: &Files, path: &Path, text: &str) -> Result<(), FileError> {
        self.check_length(text)?;
        if resolve(files, path)? != path {
            return Err(FileError::Conflict);
        }
        let metadata = create_new_file(files, path, text)?.metadata()?;
        *self = Self {
            read_only: false,
            ..Self::of(path.to_owned(), text, self.limit, &metadata)
        };
        Ok(())
    }

    /// Atomically replaces the file that `target` describes, then moves this
    /// baseline to it. Preserves the replaced file's supported metadata as [`Self::save`]
    /// does. The previous file of this baseline stays untouched unless it is
    /// the target.
    ///
    /// Rechecks the confirmed version immediately before replacing it. Writes
    /// from other processes can still race the final check, as with Save.
    pub fn overwrite(
        &mut self,
        files: &Files,
        target: &Replacement,
        text: &str,
    ) -> Result<(), FileError> {
        self.check_length(text)?;
        match resolve(files, &target.path) {
            Ok(path) if path == target.path => {}
            Ok(_) => return Err(FileError::DestinationChanged),
            Err(FileError::Io(error))
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Err(FileError::DestinationChanged);
            }
            Err(error) => return Err(error),
        }
        let source = target.unchanged(files)?;
        let properties = Properties::of(&source).map_err(FileError::Metadata)?;
        let temporary = stage_beside(files, &target.path, text, Some(&properties))?;
        let published = try_file_publication(files, &target.path, || {
            target.unchanged(files)?;
            Ok::<_, FileError>(temporary.replace(&target.path)?)
        })
        .ok_or(FileError::DestinationChanged)??;
        let metadata = published.metadata()?;
        *self = Self {
            read_only: false,
            write_only_version: target.version.digest.is_none().then_some(metadata),
            search_version: self.search_version,
            ..Self::of(target.path.clone(), text, self.limit, &metadata)
        };
        Ok(())
    }

    fn check_length(&self, text: &str) -> Result<(), FileError> {
        if text.len() as u64 > self.limit {
            return Err(FileError::TooLarge(self.limit));
        }
        Ok(())
    }

    /// Verifies the saved text and checks that the source can be written.
    fn check_writable_version(
        &self,
        files: &Files,
    ) -> Result<(Arc<str>, File, Metadata), FileError> {
        let checking_search = self.search_version.is_some();
        let limit = if checking_search {
            self.length
        } else {
            self.limit
        };
        let (text, file, metadata) = match read(files, &self.path, limit) {
            Err(FileError::TooLarge(_)) if checking_search => return Err(FileError::Conflict),
            result => result?,
        };
        if text.len() as u64 != self.length || digest_of(&text) != self.digest {
            return Err(FileError::Conflict);
        }
        check_writable(files, &self.path, &metadata)?;
        Ok((text, file, metadata))
    }

    /// Verifies the saved baseline and rejects unsupported replacement targets.
    fn check_current(&self, files: &Files) -> Result<(Arc<str>, File, Metadata), FileError> {
        let (text, file, metadata) = self.check_writable_version(files)?;
        if metadata.links > 1 {
            return Err(FileError::HardLinks);
        }
        Ok((text, file, metadata))
    }

    /// Checks both contents and file identity, including for equal-length edits
    /// and replacement files with identical contents.
    pub(crate) fn check_workspace_baseline(&self, files: &Files) -> Result<(), FileError> {
        self.workspace_current(files).map(drop)
    }

    fn workspace_current(&self, files: &Files) -> Result<(Arc<str>, File, Metadata), FileError> {
        if resolve(files, &self.path)? != self.path {
            return Err(FileError::Conflict);
        }
        let (text, file, metadata) = self.check_current(files)?;
        if metadata.identity != self.identity
            || (self.search_version).is_some_and(|version| version != metadata)
        {
            return Err(FileError::Conflict);
        }
        Ok((text, file, metadata))
    }

    /// Reads the checked file, with what it takes to put it back.
    pub(crate) fn workspace_reopen(
        &self,
        files: &Files,
    ) -> Result<(DocumentFile, Properties), FileError> {
        let (text, file, _) = self.workspace_current(files)?;
        let properties = Properties::of(&file).map_err(FileError::Metadata)?;
        Ok((DocumentFile::with_text(self.clone(), text), properties))
    }

    /// Lets a staged file take the path of the checked one.
    pub(crate) fn workspace_replace(
        &self,
        files: &Files,
        staged: TemporaryFile,
    ) -> Result<(), FileError> {
        try_file_publication(files, &self.path, || {
            let _current = self.workspace_current(files)?;
            staged.replace(&self.path)?;
            Ok(())
        })
        .ok_or(FileError::Conflict)?
    }

    /// Checks whether a replacement can be staged beside the file.
    pub(crate) fn check_replacement_parent(&self, files: &Files) -> Result<(), FileError> {
        let parent = self.path.parent().expect("a resolved file has a parent");
        check_writable(files, parent, &files.metadata(parent)?)
    }

    /// Moves the checked file into the edit's private staging slot.
    pub(crate) fn workspace_move_out(&self, files: &Files, slot: &Path) -> Result<(), FileError> {
        let _current = self.workspace_current(files)?;
        files.rename(&self.path, slot)?;
        Ok(())
    }

    /// Restores a checked deletion from its staging directory without replacing a newer entry.
    pub(crate) fn workspace_restore_removed(
        &self,
        files: &Files,
        path: &Path,
    ) -> Result<(), FileError> {
        let _current = self.workspace_current(files)?;
        if new_path(files, path)? != path {
            return Err(FileError::Conflict);
        }
        files.rename_new(&self.path, path)?;
        Ok(())
    }

    /// Removes the named file after checking the workspace baseline again.
    pub(crate) fn workspace_remove(&self, files: &Files) -> Result<(), FileError> {
        let _current = self.workspace_current(files)?;
        files.remove_file(&self.path)?;
        Ok(())
    }
}

impl DocumentFile {
    /// Loads a regular UTF-8 file, resolving symlinks to a stable absolute path.
    /// Reads at most one byte beyond `limit`, including if the file grows.
    pub fn open(files: &Files, path: impl AsRef<Path>, limit: u64) -> Result<Self, FileError> {
        Self::open_with(files, path.as_ref(), limit, None)
    }

    /// Loads a workspace file against a shared read budget. Every byte read,
    /// including rejected input and the growth probe, consumes the budget.
    pub fn open_budgeted(
        files: &Files,
        path: &Path,
        limit: u64,
        remaining: &mut u64,
    ) -> Result<Self, FileError> {
        Self::open_with(files, path, limit, Some(remaining))
    }

    fn open_with(
        files: &Files,
        path: &Path,
        limit: u64,
        budget: Option<&mut u64>,
    ) -> Result<Self, FileError> {
        let path = files.canonicalize(path)?;
        let (text, _, metadata) = read_with(files, &path, limit, budget)?;
        Ok(Self::loaded(path, text, limit, &metadata))
    }

    /// A file that was just read or written.
    fn loaded(path: PathBuf, text: Arc<str>, limit: u64, metadata: &Metadata) -> Self {
        Self {
            baseline: Baseline::of(path, &text, limit, metadata),
            text,
        }
    }

    /// Puts a baseline together with its text again.
    pub(crate) fn with_text(baseline: Baseline, text: Arc<str>) -> Self {
        debug_assert_eq!(baseline.digest, digest_of(&text));
        Self { baseline, text }
    }

    /// Shares the exact loaded or saved UTF-8 contents without copying them.
    pub fn text(&self) -> Arc<str> {
        Arc::clone(&self.text)
    }

    /// What is known about the file besides its text.
    pub fn baseline(&self) -> &Baseline {
        &self.baseline
    }

    /// Lets go of the text.
    pub fn into_baseline(self) -> Baseline {
        self.baseline
    }

    /// Captures the contents and metadata needed to restore a regular file
    /// during a workspace edit. The path must already be resolved.
    pub(crate) fn workspace_snapshot(
        files: &Files,
        path: &Path,
        limit: u64,
    ) -> Result<(Self, Properties), FileError> {
        Self::snapshot(files, path, limit, false)
    }

    /// Loads a file for replacing what was found in it, with its version.
    pub(crate) fn replacement_snapshot(
        files: &Files,
        path: &Path,
        limit: u64,
    ) -> Result<(Self, Properties), FileError> {
        Self::snapshot(files, path, limit, true)
    }

    fn snapshot(
        files: &Files,
        path: &Path,
        limit: u64,
        for_search: bool,
    ) -> Result<(Self, Properties), FileError> {
        if resolve(files, path)? != path {
            return Err(FileError::Conflict);
        }
        let (text, file, metadata) = read(files, path, limit)?;
        if for_search && file.metadata()? != metadata {
            return Err(FileError::Conflict);
        }
        let mut snapshot = Self::loaded(path.to_owned(), text, limit, &metadata);
        snapshot.baseline.search_version = for_search.then_some(metadata);
        let properties = Properties::of(&file).map_err(FileError::Metadata)?;
        Ok((snapshot, properties))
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

/// Refuses special entries before opening, then checks the opened file because
/// the name may have changed in the meantime.
fn open_regular(files: &Files, path: &Path) -> Result<(File, Metadata), FileError> {
    require_regular(&files.symlink_metadata(path)?)?;
    open_checked(files, path, Open::read())
}

/// Opens and describes a regular file, but follows no link at its name.
fn open_checked(files: &Files, path: &Path, open: Open) -> Result<(File, Metadata), FileError> {
    let file = files.open_with(path, open.without_following())?;
    let metadata = file.metadata()?;
    Ok((file, metadata))
}

/// Reads bounded UTF-8 and keeps the file open for a subsequent metadata copy.
fn read(files: &Files, path: &Path, limit: u64) -> Result<(Arc<str>, File, Metadata), FileError> {
    read_with(files, path, limit, None)
}

fn read_with(
    files: &Files,
    path: &Path,
    limit: u64,
    budget: Option<&mut u64>,
) -> Result<(Arc<str>, File, Metadata), FileError> {
    let (bytes, file, metadata) = read_bytes(files, path, limit, budget)?;
    let text = String::from_utf8(bytes).map_err(|_| FileError::InvalidUtf8)?;
    Ok((Arc::from(text), file, metadata))
}

/// Reads at most `limit` bytes and what is left of the `budget`, from which it takes
/// what was read.
fn read_bytes(
    files: &Files,
    path: &Path,
    limit: u64,
    budget: Option<&mut u64>,
) -> Result<(Vec<u8>, File, Metadata), FileError> {
    let (file, metadata) = open_regular(files, path).map_err(|error| match error {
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
    if metadata.size > limit {
        return Err(FileError::TooLarge(limit));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.size).unwrap_or_default());
    let result = (file.clone())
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

/// The digest of a text in one piece.
pub(crate) fn digest_of(text: &str) -> Digest {
    <Sha256 as sha2::Digest>::digest(text.as_bytes()).into()
}

/// The digest of a text in many pieces, in lowercase hex.
pub fn digest(text: &Rope) -> String {
    use sha2::Digest as _;
    let mut hasher = Sha256::new();
    for chunk in text.chunks() {
        hasher.update(chunk.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}
