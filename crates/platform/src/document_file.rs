//! Bounded UTF-8 file snapshots and conflict-checked replacement.
//!
//! These operations perform filesystem I/O and belong on a worker thread.
//! Snapshots preserve BOMs and line endings without interpreting them.

use std::{
    fs::{self, File, Metadata},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use ropey::Rope;
use sha2::{Digest as _, Sha256};

/// A file operation that could not complete. Failed saves retain the loaded baseline.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("could not finish writing the new file, which may contain partial data: {0}")]
    WriteNew(#[source] std::io::Error),
    #[error("not a regular file")]
    NotRegular,
    #[error("text exceeds the {0} byte limit")]
    TooLarge(u64),
    #[error("file is not UTF-8 text")]
    InvalidUtf8,
    #[error("file changed on disk; reload or resolve the conflict before saving")]
    Conflict,
    #[error("file is read-only")]
    ReadOnly,
    #[error("atomic replacement would break hard links")]
    HardLinks,
    #[error("it is a symbolic link")]
    SymbolicLink,
    #[error("it is a directory")]
    Directory,
    #[error("nothing was overwritten: it changed since you were asked; use Save As again")]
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

/// What one bounded read found at a document's path.
#[derive(Debug)]
pub enum Disk {
    /// The file loaded as a new baseline.
    Present(DocumentFile),
    /// Nothing exists at the path any more.
    Missing,
    /// Something exists that cannot be a document: the reason is for display.
    Unreadable(String),
}

/// Exclusively creates the resolved path, writes its contents and flushes them.
/// Leaves the new entry in place on a write error, since the name may already
/// identify a different file by the time cleanup runs.
fn create_new_file(path: &Path, text: &str) -> Result<(), FileError> {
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
        .map_err(FileError::WriteNew)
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
    /// other special files, files that cannot be written and hard links.
    ///
    /// Streams the entire existing file to recognize later changes, including
    /// files too large to open in the editor. Call it on a worker thread.
    pub fn inspect(path: &Path) -> Result<Self, FileError> {
        let path = resolve(path)?;
        let (file, metadata) = match open_regular(&path) {
            Ok(opened) => opened,
            Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::New(path));
            }
            Err(error) => return Err(error),
        };
        check_replaceable(&path, &metadata)?;
        let version = Version::read(&file, stamp(&metadata))?;
        Ok(Self::Existing(Replacement { path, version }))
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
            fs::symlink_metadata(&self.path)
                .is_ok_and(|current| stamp(&current) == self.version.stamp)
        };
        let (file, metadata) = match open_regular(&self.path) {
            Ok(opened) => opened,
            Err(error @ FileError::Io(_)) if still_names_version() => {
                return Err(error);
            }
            _ => return Err(FileError::DestinationChanged),
        };
        let initial = stamp(&metadata);
        if initial != self.version.stamp || Version::read(&file, initial)? != self.version {
            return Err(FileError::DestinationChanged);
        }
        let writable = check_replaceable(&self.path, &metadata);
        if !still_names_version() {
            return Err(FileError::DestinationChanged);
        }
        writable?;
        Ok((file, metadata))
    }
}

/// Identifies one state of a file: which file it is, its size, the times its
/// contents and metadata last changed, and a digest of all its contents.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Version {
    stamp: Stamp,
    digest: [u8; 32],
}

impl Version {
    /// Hashes a freshly opened descriptor up to its recorded size and checks
    /// that it still has the same length and metadata after the read.
    fn read(mut file: &File, initial: Stamp) -> Result<Self, FileError> {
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
            digest: digest.finalize().into(),
        })
    }
}

/// File identity and metadata used to detect changes before replacement.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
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

/// Device, inode, size, modification time, permissions, ownership, link count and ctime.
#[cfg(unix)]
fn stamp(metadata: &Metadata) -> Stamp {
    use std::os::unix::fs::MetadataExt;
    Stamp {
        device: metadata.dev(),
        inode: metadata.ino(),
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

/// Rejects targets that atomic replacement must not overwrite: files without
/// write permission, for anyone or for this process, and hard links.
fn check_replaceable(path: &Path, metadata: &Metadata) -> Result<(), FileError> {
    if metadata.permissions().readonly() {
        return Err(FileError::ReadOnly);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match rustix::fs::access(path, rustix::fs::Access::WRITE_OK) {
            Ok(()) => {}
            Err(rustix::io::Errno::ACCESS | rustix::io::Errno::ROFS) => {
                return Err(FileError::ReadOnly);
            }
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
        if metadata.nlink() > 1 {
            return Err(FileError::HardLinks);
        }
    }
    #[cfg(not(unix))]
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
    preserve_metadata(source, temporary.as_file(), metadata)?;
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
            Err(error) => Self::Unreadable(error.to_string()),
        }
    }
}

/// The last loaded or successfully saved contents of an existing file.
///
/// Share its immutable text with background tasks; keep edits and undo in the
/// editor buffer. A save advances this baseline only after replacement succeeds.
#[derive(Debug)]
pub struct DocumentFile {
    path: PathBuf,
    text: Arc<str>,
    limit: u64,
    read_only: bool,
}

impl DocumentFile {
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
        create_new_file(&resolved, &text)?;
        self.path = resolved;
        self.text = text;
        self.read_only = false;
        Ok(())
    }

    /// Atomically replaces the file that `target` describes, then moves this
    /// baseline to it. Preserves the replaced file's metadata as [`Self::save`]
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
        target.unchanged()?;
        temporary
            .persist(&target.path)
            .map_err(|error| error.error)?;
        self.path = target.path.clone();
        self.text = text;
        self.read_only = false;
        Ok(())
    }

    /// Writes `text` to a file that must not exist yet, as [`Self::save_as`] does,
    /// without any baseline. Resolves the parent directory first.
    /// A failed write can leave a partial file.
    /// Performs filesystem I/O; call it on a worker thread.
    pub fn create(path: &Path, text: &str) -> Result<(), FileError> {
        create_new_file(&resolve(path)?, text)
    }

    /// Loads a regular UTF-8 file, resolving symlinks to a stable absolute path.
    /// Reads at most one byte beyond `limit`, including if the file grows.
    pub fn open(path: impl AsRef<Path>, limit: u64) -> Result<Self, FileError> {
        let path = fs::canonicalize(path)?;
        let (text, _, metadata) = read(&path, limit)?;
        Ok(Self {
            path,
            text,
            limit,
            read_only: metadata.permissions().readonly(),
        })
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
    /// preserves ownership, permissions and extended attributes on Linux, including
    /// access ACLs. Elsewhere it copies portable permissions. Fails if copying
    /// supported metadata fails. Rejects symlinks, read-only files and Unix hard links.
    ///
    /// Checks disk contents again immediately before atomic replacement. An
    /// uncooperative writer can still race that check; this is not a filesystem
    /// compare-and-swap. Callers must serialize saves for the same document.
    pub fn save(&mut self, text: Arc<str>) -> Result<(), FileError> {
        if text.len() as u64 > self.limit {
            return Err(FileError::TooLarge(self.limit));
        }
        let (source, metadata) = self.check_current()?;
        if text == self.text {
            return Ok(());
        }
        let directory = self.path.parent().expect("a resolved file has a parent");
        let temporary = stage(directory, &text, &source, &metadata)?;
        let (_, current) = self.check_current()?;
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
        temporary.persist(&self.path).map_err(|error| error.error)?;
        self.text = text;
        Ok(())
    }

    /// Verifies the saved baseline and rejects unsupported replacement targets.
    fn check_current(&self) -> Result<(File, Metadata), FileError> {
        let (text, file, metadata) = read(&self.path, self.limit)?;
        if text != self.text {
            return Err(FileError::Conflict);
        }
        check_replaceable(&self.path, &metadata)?;
        Ok((file, metadata))
    }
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
    use rustix::fs::{Gid, Uid, XattrFlags, fchown, fremovexattr, fsetxattr};
    use std::os::unix::fs::MetadataExt;
    let source_attributes = attributes(source)?;
    let target_metadata = target.metadata()?;
    if (metadata.uid(), metadata.gid()) != (target_metadata.uid(), target_metadata.gid()) {
        fchown(
            target,
            Some(Uid::from_raw(metadata.uid())),
            Some(Gid::from_raw(metadata.gid())),
        )?;
    }
    if target.metadata()?.permissions() != metadata.permissions() {
        target.set_permissions(metadata.permissions())?;
    }
    let target_attributes = attributes(target)?;
    for name in target_attributes.keys() {
        if !source_attributes.contains_key(name) {
            fremovexattr(target, name.as_slice())?;
        }
    }
    for (name, value) in source_attributes {
        if target_attributes.get(&name) != Some(&value) {
            fsetxattr(target, name.as_slice(), &value, XattrFlags::empty())?;
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn preserve_metadata(_: &File, target: &File, metadata: &Metadata) -> std::io::Result<()> {
    if target.metadata()?.permissions() != metadata.permissions() {
        target.set_permissions(metadata.permissions())?;
    }
    Ok(())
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
    open_checked(path)
}

/// Opens the last component without following links or waiting on a FIFO.
fn open_checked(path: &Path) -> Result<(File, Metadata), FileError> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        match open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(descriptor) => File::from(descriptor),
            Err(rustix::io::Errno::LOOP) => return Err(FileError::SymbolicLink),
            Err(error) => return Err(std::io::Error::from(error).into()),
        }
    };
    #[cfg(not(unix))]
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    require_regular(&metadata)?;
    Ok((file, metadata))
}

/// Reads bounded UTF-8 and keeps the descriptor for a subsequent metadata copy.
fn read(path: &Path, limit: u64) -> Result<(Arc<str>, File, Metadata), FileError> {
    let (file, metadata) = open_regular(path).map_err(|error| match error {
        FileError::Directory | FileError::SymbolicLink => FileError::NotRegular,
        other => other,
    })?;
    let mut bytes = Vec::new();
    (&file)
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(FileError::TooLarge(limit));
    }
    let text = String::from_utf8(bytes).map_err(|_| FileError::InvalidUtf8)?;
    Ok((Arc::from(text), file, metadata))
}

/// The SHA-256 of `text`, in lowercase hex. Equal digests mean equal text.
pub fn digest(text: &Rope) -> String {
    let mut hasher = Sha256::new();
    for chunk in text.chunks() {
        hasher.update(chunk.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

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
            let modified = Version::read(&file, stamp(&metadata)).unwrap();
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
        let worker = std::thread::spawn(move || send.send(open_checked(&path)).unwrap());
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

        assert!(matches!(open_checked(&path), Err(FileError::SymbolicLink)));
    }
}
