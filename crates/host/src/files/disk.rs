//! The files of the computer this program runs on.

use std::{
    fs, io,
    os::unix::fs::{
        DirBuilderExt as _, FileExt as _, FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _,
        PermissionsExt as _,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use notify::{
    Event, EventKind, RecommendedWatcher, RecursiveMode,
    event::{AccessKind, AccessMode},
};
use rustix::{
    fs::{Access, CWD, Gid, OFlags, RenameFlags, Uid, XattrFlags},
    io::Errno,
};

use super::{
    Attributes, ChangeHandler, Entries, Entry, File, FileSystem, Handle, Identity, Kind, Metadata,
    Moment, Open, Watcher, not_regular,
};

/// Gives an entry another name that is not taken, on a file system that cannot do so in
/// one step.
fn rename_in_steps(from: &Path, to: &Path) -> io::Result<()> {
    // A file can have both names for a moment, which fails as well for a name that is
    // taken.
    match fs::hard_link(from, to) {
        Ok(()) => return fs::remove_file(from),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error),
        Err(_) => {}
    }
    // A folder cannot, and nothing can on some file systems.
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(error) => Err(error),
    }
}

/// Most bytes of names, and of one value, among the extended attributes.
const MAX_ATTRIBUTE_BYTES: usize = 64 * 1024;
/// Most bytes of all values together.
const MAX_ATTRIBUTES_BYTES: usize = 1024 * 1024;

/// The files of the computer this program runs on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Disk;

impl FileSystem for Disk {
    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        fs::metadata(path).map(|found| describe(&found))
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata> {
        fs::symlink_metadata(path).map(|found| describe(&found))
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        fs::canonicalize(path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        fs::read_link(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Entries> {
        Ok(Box::new(fs::read_dir(path)?.map(|entry| {
            let entry = entry?;
            Ok(Entry {
                name: entry.file_name(),
                kind: kind(entry.file_type()?),
            })
        })))
    }

    fn open_with(&self, path: &Path, open: Open) -> io::Result<File> {
        let found = if open.follow && !open.exclusive {
            self.metadata(path)
        } else {
            self.symlink_metadata(path)
        };
        match found {
            Ok(found) if !found.is_file() && !open.exclusive => {
                return Err(not_regular(found.kind));
            }
            Ok(_) => {}
            Err(error) if open.create && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut flags = OFlags::NONBLOCK;
        if !open.follow {
            flags |= OFlags::NOFOLLOW;
        }
        let file = fs::OpenOptions::new()
            .read(open.read)
            .write(open.write && !open.append)
            .append(open.append)
            .truncate(open.truncate)
            .create(open.create)
            .create_new(open.exclusive)
            .mode(open.mode)
            .custom_flags(flags.bits().cast_signed())
            .open(path)?;
        // Something else may have got the name since it was looked at.
        let opened = file.metadata()?;
        if !opened.is_file() {
            return Err(not_regular(describe(&opened).kind));
        }
        Ok(File::new(Opened {
            file,
            is_locked: AtomicBool::new(false),
        }))
    }

    fn create_dir_with(&self, path: &Path, mode: u32) -> io::Result<()> {
        fs::DirBuilder::new().mode(mode).create(path)
    }

    fn symlink(&self, target: &Path, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        if !self.symlink_metadata(path)?.is_dir() {
            return Err(Errno::NOTDIR.into());
        }
        // It does not follow a link that takes the place of a folder meanwhile,
        // but leaves a folder whose path goes through one of its own entries.
        fs::remove_dir_all(fs::canonicalize(path)?)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        match rustix::fs::renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
            // Some file systems, such as NFS, cannot do this in one step.
            Err(Errno::INVAL) => rename_in_steps(from, to),
            renamed => Ok(renamed?),
        }
    }

    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    fn user(&self) -> u32 {
        rustix::process::geteuid().as_raw()
    }

    fn check_writable(&self, path: &Path) -> io::Result<()> {
        Ok(rustix::fs::access(path, Access::WRITE_OK)?)
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        fs::File::open(path)?.sync_all()
    }

    fn watcher(&self, mut changed: ChangeHandler) -> notify::Result<Box<dyn Watcher>> {
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let is_read = event.as_ref().is_ok_and(|event| match event.kind {
                EventKind::Access(kind) => kind != AccessKind::Close(AccessMode::Write),
                _ => false,
            });
            if !is_read {
                changed(event);
            }
        });
        Ok(Box::new(watcher?))
    }
}

impl Watcher for RecommendedWatcher {
    fn watch(&mut self, path: &Path, depth: RecursiveMode) -> notify::Result<()> {
        notify::Watcher::watch(self, path, depth)
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        notify::Watcher::unwatch(self, path)
    }
}

/// An open file.
struct Opened {
    file: fs::File,
    is_locked: AtomicBool,
}

impl Drop for Opened {
    fn drop(&mut self) {
        // A program that is just being started may have the file open as well,
        // which would keep the lock.
        if self.is_locked.load(Ordering::Relaxed) {
            let _ = self.file.unlock();
        }
    }
}

impl Handle for Opened {
    fn metadata(&self) -> io::Result<Metadata> {
        self.file.metadata().map(|found| describe(&found))
    }

    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        self.file.read_at(buffer, offset)
    }

    fn write_at(&self, bytes: &[u8], offset: u64) -> io::Result<usize> {
        self.file.write_at(bytes, offset)
    }

    fn sync(&self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn set_mode(&self, mode: u32) -> io::Result<()> {
        self.file.set_permissions(fs::Permissions::from_mode(mode))
    }

    fn set_modified(&self, time: Moment) -> io::Result<()> {
        self.file.set_modified(time.into())
    }

    fn set_owner(&self, owner: Option<u32>, group: Option<u32>) -> io::Result<()> {
        Ok(rustix::fs::fchown(
            &self.file,
            owner.map(Uid::from_raw),
            group.map(Gid::from_raw),
        )?)
    }

    fn attributes(&self) -> io::Result<Attributes> {
        let mut names = vec![0; MAX_ATTRIBUTE_BYTES];
        let count = match rustix::fs::flistxattr(&self.file, names.as_mut_slice()) {
            Ok(count) => count,
            Err(Errno::NOTSUP) => return Ok(Attributes::new()),
            Err(error) => return Err(error.into()),
        };
        let mut attributes = Attributes::new();
        let mut total = 0;
        let mut value = vec![0; MAX_ATTRIBUTE_BYTES];
        for name in names[..count]
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
        {
            let count = rustix::fs::fgetxattr(&self.file, name, value.as_mut_slice())?;
            total += count;
            if total > MAX_ATTRIBUTES_BYTES {
                return Err(io::Error::other("file attributes exceed the 1 MiB limit"));
            }
            attributes.insert(name.to_vec(), value[..count].to_vec());
        }
        Ok(attributes)
    }

    fn set_attribute(&self, name: &[u8], value: Option<&[u8]>) -> io::Result<()> {
        Ok(match value {
            Some(value) => rustix::fs::fsetxattr(&self.file, name, value, XattrFlags::empty()),
            None => rustix::fs::fremovexattr(&self.file, name),
        }?)
    }

    fn try_lock(&self) -> io::Result<bool> {
        match self.file.try_lock() {
            Ok(()) => {
                self.is_locked.store(true, Ordering::Relaxed);
                Ok(true)
            }
            Err(fs::TryLockError::WouldBlock) => Ok(false),
            Err(fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

fn kind(found: fs::FileType) -> Kind {
    if found.is_file() {
        Kind::File
    } else if found.is_dir() {
        Kind::Folder
    } else if found.is_symlink() {
        Kind::Link
    } else if found.is_socket() {
        Kind::Socket
    } else {
        Kind::Other
    }
}

fn describe(found: &fs::Metadata) -> Metadata {
    let moment = |seconds, nanoseconds: i64| Moment {
        seconds,
        nanoseconds: u32::try_from(nanoseconds).unwrap_or_default(),
    };
    Metadata {
        kind: kind(found.file_type()),
        size: found.len(),
        mode: found.mode() & 0o7777,
        owner: found.uid(),
        group: found.gid(),
        links: found.nlink(),
        identity: Identity {
            volume: found.dev(),
            index: found.ino(),
        },
        modified: moment(found.mtime(), found.mtime_nsec()),
        changed: moment(found.ctime(), found.ctime_nsec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_never_take_a_name_from_another_entry() {
        let home = tempfile::tempdir().unwrap();
        let at = |name: &str| home.path().join(name);
        let taken = |from, to| {
            let error = rename_in_steps(&at(from), &at(to)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{from} {to}");
        };
        fs::write(at("file"), "text").unwrap();
        fs::write(at("other"), "other").unwrap();
        fs::create_dir(at("folder")).unwrap();
        fs::write(at("folder/in"), "").unwrap();
        fs::create_dir(at("empty")).unwrap();
        taken("file", "other");
        taken("file", "empty");
        taken("folder", "empty");
        taken("folder", "other");

        rename_in_steps(&at("file"), &at("moved")).unwrap();
        assert_eq!(fs::read_to_string(at("moved")).unwrap(), "text");
        assert_eq!(fs::metadata(at("moved")).unwrap().nlink(), 1);
        rename_in_steps(&at("folder"), &at("renamed")).unwrap();
        assert!(at("renamed/in").exists());
        assert!(!at("file").exists() && !at("folder").exists());
        assert_eq!(fs::read_to_string(at("other")).unwrap(), "other");
        let missing = rename_in_steps(&at("file"), &at("new")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }
}
