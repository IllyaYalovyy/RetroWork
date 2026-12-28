//! Rules that every file system keeps, checked on the disk and in memory.

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _},
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use notify::RecursiveMode;
use proptest::prelude::*;
use retrowork_host::files::{
    Access, Disk, Files, Guarded, Kind, Memory, Moment, Open, TemporaryFile, TemporaryFolder,
};

/// Runs a check with an empty folder on the disk, then with one in memory.
fn everywhere(check: impl Fn(&Files, &Path)) {
    let folder = tempfile::tempdir().unwrap();
    println!("on the disk");
    let disk: Files = Arc::new(Disk);
    check(&disk, &folder.path().canonicalize().unwrap());
    println!("in memory");
    let memory: Files = Arc::new(Memory::new());
    memory.create_dir_all(Path::new("/home/me")).unwrap();
    check(&memory, Path::new("/home/me"));
}

fn names(files: &Files, folder: &Path) -> BTreeSet<String> {
    (files.read_dir(folder).unwrap())
        .map(|entry| entry.unwrap().name.into_string().unwrap())
        .collect()
}

#[track_caller]
fn fails<T>(result: std::io::Result<T>, kind: ErrorKind) {
    assert_eq!(result.err().map(|error| error.kind()), Some(kind));
}

#[test]
fn a_written_file_is_read_back() {
    everywhere(|files, home| {
        let path = home.join("a.txt");
        files.write(&path, b"one two").unwrap();
        files.write(&path, b"three").unwrap();
        assert_eq!(files.read(&path).unwrap(), b"three");
        assert_eq!(files.read_to_string(&path).unwrap(), "three");
        assert!(files.is_file(&path) && files.exists(&path) && !files.is_dir(&path));
        let mut file = files.open_with(&path, Open::append()).unwrap();
        file.write_all(b" four").unwrap();
        file.write_all(b" five").unwrap();
        assert_eq!(files.read_to_string(&path).unwrap(), "three four five");
        fails(files.read(&home.join("missing")), ErrorKind::NotFound);
        files.write(&path, &[0xff, 0xfe]).unwrap();
        fails(files.read_to_string(&path), ErrorKind::InvalidData);
    });
}

#[test]
fn a_file_over_the_limit_is_not_read() {
    everywhere(|files, home| {
        let path = home.join("a.txt");
        files.write(&path, b"12345").unwrap();
        assert_eq!(files.read_up_to(&path, 5).unwrap(), b"12345");
        fails(files.read_up_to(&path, 4), ErrorKind::FileTooLarge);
    });
}

#[test]
fn an_open_file_has_a_position() {
    everywhere(|files, home| {
        let path = home.join("a.txt");
        files.write(&path, b"0123456789").unwrap();
        let mut file = files.open_with(&path, Open::change()).unwrap();
        let mut other = file.clone();
        file.seek(SeekFrom::Start(4)).unwrap();
        file.write_all(b"xx").unwrap();
        let mut rest = String::new();
        file.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "6789");
        file.seek(SeekFrom::End(-1)).unwrap();
        file.write_all(b"9ab").unwrap();
        let mut all = String::new();
        other.read_to_string(&mut all).unwrap();
        assert_eq!(all, "0123xx6789ab");
        assert_eq!(file.seek(SeekFrom::Current(-2)).unwrap(), 10);
        fails(file.seek(SeekFrom::Current(-11)), ErrorKind::InvalidInput);
        // A gap is filled with zeros.
        file.seek(SeekFrom::Start(14)).unwrap();
        file.write_all(b"z").unwrap();
        assert_eq!(files.read(&path).unwrap()[11..], *b"b\0\0z");
    });
}

#[test]
fn a_handle_only_does_what_it_was_opened_for() {
    everywhere(|files, home| {
        let path = home.join("a.txt");
        files.write(&path, b"text").unwrap();
        assert!(files.open(&path).unwrap().write_all(b"x").is_err());
        let mut written = files.open_with(&path, Open::write()).unwrap();
        assert!(written.read(&mut [0; 4]).is_err());
    });
}

#[test]
fn only_regular_files_open() {
    everywhere(|files, home| {
        fails(files.open(home), ErrorKind::IsADirectory);
        fails(files.write(home, b""), ErrorKind::IsADirectory);
        files.write(&home.join("a"), b"text").unwrap();
        files.symlink(Path::new("a"), &home.join("link")).unwrap();
        assert_eq!(files.read(&home.join("link")).unwrap(), b"text");
        let link = Open::read().without_following();
        let error = files.open_with(&home.join("link"), link).unwrap_err();
        assert_eq!(
            error.raw_os_error(),
            Some(rustix::io::Errno::LOOP.raw_os_error())
        );
    });
}

#[test]
fn a_pipe_without_a_writer_does_not_hold_up_anybody() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&path).status();
    assert!(made.unwrap().success());
    fails(Disk::open_pipe(&path), ErrorKind::InvalidInput);
    assert_eq!(Disk::kind(&path), Kind::Other);
}

#[test]
fn a_socket_is_told_apart() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    assert_eq!(Disk::kind(&path), Kind::Socket);
    assert_eq!(Disk::first_kind(folder.path()), Kind::Socket);
}

/// Shortens the calls of a file system that is not behind [`Files`].
trait OnDisk {
    fn open_pipe(path: &Path) -> std::io::Result<()>;
    fn kind(path: &Path) -> Kind;
    fn first_kind(folder: &Path) -> Kind;
}

impl OnDisk for Disk {
    fn open_pipe(path: &Path) -> std::io::Result<()> {
        retrowork_host::files::FileSystem::open(&Self, path).map(drop)
    }

    fn kind(path: &Path) -> Kind {
        retrowork_host::files::FileSystem::metadata(&Self, path)
            .unwrap()
            .kind
    }

    fn first_kind(folder: &Path) -> Kind {
        let mut entries = retrowork_host::files::FileSystem::read_dir(&Self, folder).unwrap();
        entries.next().unwrap().unwrap().kind
    }
}

#[test]
fn a_new_file_never_takes_the_place_of_another() {
    everywhere(|files, home| {
        let path = home.join("a");
        let mut file = files.open_with(&path, Open::new_file()).unwrap();
        file.write_all(b"mine").unwrap();
        fails(
            files.open_with(&path, Open::new_file()),
            ErrorKind::AlreadyExists,
        );
        fails(
            files.open_with(home, Open::new_file()),
            ErrorKind::AlreadyExists,
        );
        // Nor does it go where a link without a target points.
        files
            .symlink(Path::new("nowhere"), &home.join("link"))
            .unwrap();
        let through = files.open_with(&home.join("link"), Open::new_file());
        fails(through, ErrorKind::AlreadyExists);
        files.write(&home.join("link"), b"there").unwrap();
        assert_eq!(files.read(&home.join("nowhere")).unwrap(), b"there");
    });
}

#[test]
fn metadata_tells_files_and_their_versions_apart() {
    everywhere(|files, home| {
        let (one, two, link) = (home.join("one"), home.join("two"), home.join("link"));
        files.write(&one, b"text").unwrap();
        files.write(&two, b"text").unwrap();
        files.symlink(Path::new("one"), &link).unwrap();
        let first = files.metadata(&one).unwrap();
        assert_eq!((first.kind, first.size, first.links), (Kind::File, 4, 1));
        assert_ne!(first.identity, files.metadata(&two).unwrap().identity);
        assert_eq!(files.metadata(&link).unwrap(), first);
        let link = files.symlink_metadata(&link).unwrap();
        assert!(link.is_symlink() && link.size == 3);
        assert_eq!(files.open(&one).unwrap().metadata().unwrap(), first);
        std::thread::sleep(Duration::from_millis(20));
        files.write(&one, b"next").unwrap();
        let next = files.metadata(&one).unwrap();
        assert_eq!(next.identity, first.identity);
        assert!(next.modified > first.modified && next.changed > first.changed);
        assert!(files.metadata(home).unwrap().is_dir());
    });
}

#[test]
fn a_copy_can_be_as_old_as_its_original() {
    everywhere(|files, home| {
        let path = home.join("a");
        files.write(&path, b"old").unwrap();
        let before = files.metadata(&path).unwrap();
        let time = Moment {
            seconds: 1_000_000_000,
            nanoseconds: 500_000_000,
        };
        files
            .open_with(&path, Open::change())
            .unwrap()
            .set_modified(time)
            .unwrap();
        let after = files.metadata(&path).unwrap();
        assert_eq!(after.modified, time);
        assert!(
            after.changed >= before.changed,
            "this tells that it was set"
        );
    });
}

#[test]
fn an_open_file_survives_the_loss_of_its_name() {
    everywhere(|files, home| {
        let path = home.join("a");
        files.write(&path, b"old").unwrap();
        let mut file = files.open(&path).unwrap();
        let identity = file.metadata().unwrap().identity;
        files.remove_file(&path).unwrap();
        files.write(&path, b"new").unwrap();
        assert_ne!(files.metadata(&path).unwrap().identity, identity);
        assert_eq!(file.metadata().unwrap().links, 0);
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "old");
    });
}

#[test]
fn folders_are_made_listed_and_removed() {
    everywhere(|files, home| {
        let deep = home.join("a/b/c");
        fails(files.create_dir(&deep), ErrorKind::NotFound);
        files.create_dir_all(&deep).unwrap();
        files.create_dir_all(&deep).unwrap();
        fails(files.create_dir(&deep), ErrorKind::AlreadyExists);
        files.write(&home.join("a/file"), b"").unwrap();
        files.symlink(&deep, &home.join("a/link")).unwrap();
        let mut kinds: Vec<_> = (files.read_dir(&home.join("a")).unwrap())
            .map(|entry| entry.unwrap())
            .map(|entry| (entry.name.into_string().unwrap(), entry.kind))
            .collect();
        kinds.sort_by(|one, other| one.0.cmp(&other.0));
        assert_eq!(
            kinds,
            [
                ("b".to_owned(), Kind::Folder),
                ("file".to_owned(), Kind::File),
                ("link".to_owned(), Kind::Link),
            ]
        );
        fails(
            files.remove_dir(&home.join("a")),
            ErrorKind::DirectoryNotEmpty,
        );
        fails(
            files.remove_dir(&home.join("a/file")),
            ErrorKind::NotADirectory,
        );
        fails(files.remove_file(&deep), ErrorKind::IsADirectory);
        fails(
            files.create_dir_all(&home.join("a/file/x")),
            ErrorKind::NotADirectory,
        );
        files.sync_dir(home).unwrap();
        files.create_dir(&home.join("kept")).unwrap();
        files.write(&home.join("kept/file"), b"").unwrap();
        files
            .symlink(&home.join("kept"), &home.join("a/b/out"))
            .unwrap();
        fails(
            files.remove_dir_all(&home.join("a/link")),
            ErrorKind::NotADirectory,
        );
        files.remove_dir_all(&home.join("a")).unwrap();
        assert_eq!(names(files, home), BTreeSet::from(["kept".to_owned()]));
        assert!(files.is_file(&home.join("kept/file")));
        fails(files.remove_dir_all(&home.join("a")), ErrorKind::NotFound);
    });
}

#[test]
fn a_path_is_resolved_as_the_folders_are() {
    everywhere(|files, home| {
        files.create_dir_all(&home.join("real/inner")).unwrap();
        files.write(&home.join("real/file"), b"").unwrap();
        let link = |target: &str, name: &str| {
            files.symlink(Path::new(target), &home.join(name)).unwrap();
        };
        link("real/inner", "short");
        link("loop", "loop");
        link("missing", "dangling");
        let resolved = files.canonicalize(&home.join("short/../file")).unwrap();
        assert_eq!(resolved, home.join("real/file"));
        assert_eq!(
            files.canonicalize(&home.join("./real/.")).unwrap(),
            home.join("real")
        );
        assert_eq!(
            files.read_link(&home.join("short")).unwrap(),
            Path::new("real/inner")
        );
        fails(files.read_link(&home.join("real")), ErrorKind::InvalidInput);
        fails(
            files.canonicalize(&home.join("dangling")),
            ErrorKind::NotFound,
        );
        assert!(!files.exists(&home.join("dangling")));
        assert!(files.symlink_metadata(&home.join("dangling")).is_ok());
        assert!(files.canonicalize(&home.join("loop")).is_err());
        fails(
            files.metadata(&home.join("real/file/x")),
            ErrorKind::NotADirectory,
        );
    });
}

#[test]
fn a_name_that_is_not_text_stays_as_it_is() {
    everywhere(|files, home| {
        let name = OsStr::from_bytes(b"caf\xe9");
        files.write(&home.join(name), b"").unwrap();
        let listed = files.read_dir(home).unwrap().next().unwrap().unwrap();
        assert_eq!(listed.name, name);
        assert_eq!(
            files.canonicalize(&home.join(name)).unwrap(),
            home.join(name)
        );
    });
}

#[test]
fn renaming_replaces_only_when_it_may() {
    everywhere(|files, home| {
        let (one, two) = (home.join("one"), home.join("two"));
        files.write(&one, b"1").unwrap();
        files.write(&two, b"2").unwrap();
        fails(files.rename_new(&one, &two), ErrorKind::AlreadyExists);
        assert_eq!(files.read(&two).unwrap(), b"2");
        let identity = files.metadata(&one).unwrap().identity;
        files.rename(&one, &two).unwrap();
        assert_eq!(files.metadata(&two).unwrap().identity, identity);
        files.rename_new(&two, &one).unwrap();
        assert_eq!(names(files, home), BTreeSet::from(["one".to_owned()]));
        files.create_dir_all(&home.join("folder/inner")).unwrap();
        fails(
            files.rename(&one, &home.join("folder")),
            ErrorKind::IsADirectory,
        );
        fails(
            files.rename(&home.join("folder"), &one),
            ErrorKind::NotADirectory,
        );
        let inside = home.join("folder/inner/folder");
        fails(
            files.rename(&home.join("folder"), &inside),
            ErrorKind::InvalidInput,
        );
        files.symlink(Path::new("one"), &home.join("link")).unwrap();
        files
            .rename(&home.join("link"), &home.join("folder/link"))
            .unwrap();
        assert!(
            files
                .symlink_metadata(&home.join("folder/link"))
                .unwrap()
                .is_symlink()
        );
        fails(files.rename(&home.join("gone"), &one), ErrorKind::NotFound);
    });
}

#[test]
fn permission_bits_are_kept_and_obeyed() {
    if rustix::process::geteuid().is_root() {
        println!("skipped: nothing is refused to root");
        return;
    }
    everywhere(|files, home| {
        let path = home.join("a");
        let private = Open::new_file().with_mode(0o600);
        let file = files.open_with(&path, private).unwrap();
        assert_eq!(file.metadata().unwrap().mode, 0o600);
        file.set_mode(0o400).unwrap();
        fails(files.write(&path, b"x"), ErrorKind::PermissionDenied);
        fails(files.check_writable(&path), ErrorKind::PermissionDenied);
        files.set_mode(&path, 0o200).unwrap();
        files.check_writable(&path).unwrap();
        fails(files.open(&path), ErrorKind::PermissionDenied);
        let folder = home.join("folder");
        files.create_dir_with(&folder, 0o700).unwrap();
        files.write(&folder.join("b"), b"").unwrap();
        files.set_mode(&folder, 0o500).unwrap();
        fails(
            files.remove_file(&folder.join("b")),
            ErrorKind::PermissionDenied,
        );
        fails(
            files.write(&folder.join("c"), b""),
            ErrorKind::PermissionDenied,
        );
        files.set_mode(&folder, 0o000).unwrap();
        fails(
            files.read_dir(&folder).map(drop),
            ErrorKind::PermissionDenied,
        );
        fails(
            files.metadata(&folder.join("b")),
            ErrorKind::PermissionDenied,
        );
        files.set_mode(&folder, 0o700).unwrap();
    });
}

#[test]
fn attributes_belong_to_the_file() {
    everywhere(|files, home| {
        let path = home.join("a");
        files.write(&path, b"").unwrap();
        let file = files.open(&path).unwrap();
        let Ok(()) = file.set_attribute(b"user.note", Some(b"one")) else {
            println!("skipped: this disk keeps no attributes");
            return;
        };
        file.set_attribute(b"user.note", Some(b"two")).unwrap();
        let read = || files.open(&path).unwrap().attributes().unwrap();
        assert_eq!(read()[b"user.note".as_slice()], b"two");
        file.set_attribute(b"user.note", None).unwrap();
        assert!(!read().contains_key(b"user.note".as_slice()));
        assert!(file.set_attribute(b"user.note", None).is_err());
        let found = file.metadata().unwrap();
        file.set_owner(Some(found.owner), Some(found.group))
            .unwrap();
    });
}

#[test]
fn a_lock_ends_with_its_last_handle() {
    everywhere(|files, home| {
        let path = home.join("lock");
        files.write(&path, b"").unwrap();
        let first = files.open_with(&path, Open::change()).unwrap();
        let second = files.open_with(&path, Open::change()).unwrap();
        assert!(first.try_lock().unwrap());
        assert!(!second.try_lock().unwrap());
        let clone = first.clone();
        drop(first);
        assert!(!second.try_lock().unwrap());
        drop(clone);
        assert!(second.try_lock().unwrap());
    });
}

#[test]
fn a_temporary_file_goes_unless_it_gets_a_name() {
    everywhere(|files, home| {
        let mut file = TemporaryFile::new(files, home, ".new-").unwrap();
        file.file_mut().write_all(b"text").unwrap();
        assert_eq!(files.metadata(file.path()).unwrap().mode, 0o600);
        assert!(names(files, home).first().unwrap().starts_with(".new-"));
        drop(file);
        assert!(names(files, home).is_empty());
        let path = home.join("final");
        let mut file = TemporaryFile::new(files, home, "").unwrap();
        file.file_mut().write_all(b"one").unwrap();
        file.publish(&path).unwrap();
        let mut file = TemporaryFile::new(files, home, "").unwrap();
        file.file_mut().write_all(b"two").unwrap();
        fails(file.publish(&path), ErrorKind::AlreadyExists);
        assert_eq!(files.read(&path).unwrap(), b"one");
        let mut file = TemporaryFile::new(files, home, "").unwrap();
        file.file_mut().write_all(b"three").unwrap();
        file.replace(&path).unwrap();
        assert_eq!(files.read(&path).unwrap(), b"three");
        assert_eq!(names(files, home), BTreeSet::from(["final".to_owned()]));
    });
}

#[test]
fn a_temporary_file_can_have_the_rights_of_any_new_file() {
    everywhere(|files, home| {
        let usual = home.join("usual");
        files.write(&usual, b"").unwrap();
        let file = TemporaryFile::with_usual_rights(files, home, "").unwrap();
        let mode = |path| files.metadata(path).unwrap().mode;
        assert_eq!(mode(file.path()), mode(&usual));
    });
}

#[test]
fn a_temporary_folder_goes_with_everything_in_it() {
    everywhere(|files, home| {
        let folder = TemporaryFolder::new(files, home, "work-").unwrap();
        assert_eq!(files.metadata(folder.path()).unwrap().mode, 0o700);
        files.create_dir_all(&folder.path().join("a/b")).unwrap();
        files.write(&folder.path().join("a/b/c"), b"").unwrap();
        drop(folder);
        assert!(names(files, home).is_empty());
        let kept = TemporaryFolder::new(files, home, "").unwrap().keep();
        assert!(files.is_dir(&kept));
    });
}

#[test]
fn a_guard_decides_about_each_use() {
    everywhere(|files, home| {
        let (kept, free) = (home.join("kept"), home.join("free"));
        files.write(&kept, b"old").unwrap();
        let of_kept = kept.clone();
        let guarded: Files = Arc::new(Guarded::new(Files::clone(files), move |access, path| {
            if access != Access::Read && path == of_kept {
                return Err(ErrorKind::ReadOnlyFilesystem.into());
            }
            Ok(())
        }));
        assert_eq!(guarded.read(&kept).unwrap(), b"old");
        let refused = ErrorKind::ReadOnlyFilesystem;
        fails(guarded.write(&kept, b"new"), refused);
        fails(guarded.remove_file(&kept), refused);
        guarded.write(&free, b"new").unwrap();
        fails(guarded.rename(&free, &kept), refused);
        fails(guarded.rename_new(&kept, &home.join("moved")), refused);
        fails(guarded.set_mode(&kept, 0o600), refused);
        fails(guarded.symlink(&free, &kept), refused);
        fails(guarded.create_dir(&kept), refused);
        assert_eq!(files.read(&kept).unwrap(), b"old");
        assert_eq!(names(&guarded, home), names(files, home));
    });
}

#[test]
fn a_guard_can_stop_the_writing_of_an_open_file() {
    everywhere(|files, home| {
        let guard = Guarded::new(Files::clone(files), |_, _| Ok(()));
        let guarded: Files = Arc::new(guard.clone());
        let path = home.join("a.txt");
        let mut file = guarded.open_with(&path, Open::write()).unwrap();
        file.write_all(b"one").unwrap();
        file.set_mode(0o600).unwrap();
        guard.set_guard(|access, _| match access {
            Access::Change => Err(ErrorKind::StorageFull.into()),
            _ => Ok(()),
        });
        fails(file.write_all(b"two"), ErrorKind::StorageFull);
        fails(file.sync(), ErrorKind::StorageFull);
        file.set_owner(None, None).unwrap();
        file.set_mode(0o640).unwrap();
        assert_eq!(file.metadata().unwrap().size, 3);
        assert!(file.try_lock().unwrap());
        assert_eq!(files.read(&path).unwrap(), b"one");
    });
}

#[test]
fn a_use_can_be_held_until_a_test_goes_on() {
    const SOON: Duration = Duration::from_secs(20);
    everywhere(|files, home| {
        let guard = Guarded::new(Files::clone(files), |_, _| Ok(()));
        let guarded: Files = Arc::new(guard.clone());
        let (held, other) = (home.join("held"), home.join("other"));
        for is_refused in [false, true] {
            let of_held = held.clone();
            let paused =
                guard.pause(move |access, path| access == Access::Change && path == of_held);
            guarded.write(&other, b"new").unwrap();
            assert!(!guarded.exists(&held));
            let (writer, path) = (Files::clone(&guarded), held.clone());
            let writing = std::thread::spawn(move || writer.write(&path, b"new"));
            paused.wait(SOON);
            assert!(!files.exists(&held));
            // Only the first one is held.
            guarded.write(&held, b"second").unwrap();
            guarded.remove_file(&held).unwrap();
            if is_refused {
                paused.fail(ErrorKind::StorageFull.into());
                fails(writing.join().unwrap(), ErrorKind::StorageFull);
            } else {
                drop(paused);
                writing.join().unwrap().unwrap();
                files.remove_file(&held).unwrap();
            }
        }
    });
}

#[test]
fn a_crash_leaves_the_files_and_nothing_that_used_them() {
    let memory = Memory::new();
    let files: Files = Arc::new(memory.clone());
    let (kept, removed) = (Path::new("/kept"), Path::new("/removed"));
    files.write(kept, b"one").unwrap();
    files.write(removed, b"two").unwrap();
    let identity = files.metadata(kept).unwrap().identity;
    let mut open = files.open_with(kept, Open::change()).unwrap();
    assert!(open.try_lock().unwrap());
    let _still_open = files.open(removed).unwrap();
    files.remove_file(removed).unwrap();

    let after: Files = Arc::new(memory.after_crash(|_| true));
    open.write_all(b"six").unwrap();
    assert_eq!(
        names(&after, Path::new("/")),
        BTreeSet::from(["kept".to_owned()])
    );
    assert_eq!(after.read(kept).unwrap(), b"one");
    assert_eq!(after.metadata(kept).unwrap().identity, identity);
    assert!(after.open(kept).unwrap().try_lock().unwrap());
    after.write(kept, b"new").unwrap();
    assert_eq!(files.read(kept).unwrap(), b"six");
}

#[test]
fn what_nobody_has_synced_can_go_with_the_power() {
    let memory = Memory::new();
    let files: Files = Arc::new(memory.clone());
    let folder = Path::new("/folder");
    let synced = |path: &Path, text: &[u8]| {
        let mut file = files.open_with(path, Open::write()).unwrap();
        file.write_all(text).unwrap();
        file.sync().unwrap();
    };
    files.create_dir(folder).unwrap();
    files.sync_dir(Path::new("/")).unwrap();
    for name in ["changed", "moved", "removed"] {
        synced(&folder.join(name), b"old");
    }
    files.sync_dir(folder).unwrap();
    files.write(&folder.join("changed"), b"new").unwrap();
    synced(&folder.join("made"), b"new");
    files.write(&folder.join("written"), b"new").unwrap();
    (files.rename(&folder.join("moved"), &folder.join("away"))).unwrap();
    files.remove_file(&folder.join("removed")).unwrap();

    let after = |survives: fn(Kind) -> bool| {
        let files: Files = Arc::new(memory.after_crash(survives));
        let texts = names(&files, folder).into_iter().map(|name| {
            let text = files.read_to_string(&folder.join(&name)).unwrap();
            format!("{name}: {text}")
        });
        texts.collect::<Vec<_>>()
    };
    let former = ["changed: old", "moved: old", "removed: old"];
    assert_eq!(after(|_| false), former);
    let contents = ["changed: new", "moved: old", "removed: old"];
    assert_eq!(after(|kind| kind == Kind::File), contents);
    let names = ["away: old", "changed: old", "made: new", "written: "];
    assert_eq!(after(|kind| kind == Kind::Folder), names);
    let all = ["away: old", "changed: new", "made: new", "written: new"];
    assert_eq!(after(|_| true), all);

    // A folder that was not synced itself is not there, whatever is in it.
    files.create_dir(Path::new("/late")).unwrap();
    synced(Path::new("/late/file"), b"");
    files.sync_dir(Path::new("/late")).unwrap();
    let after: Files = Arc::new(memory.after_crash(|kind| kind == Kind::File));
    assert!(!after.exists(Path::new("/late")));
    files.sync_dir(Path::new("/")).unwrap();
    let after: Files = Arc::new(memory.after_crash(|_| false));
    assert!(after.exists(Path::new("/late/file")));
}

#[test]
fn a_watcher_sees_what_happens_where_it_looks() {
    everywhere(|files, home| {
        files.create_dir_all(&home.join("near/deep")).unwrap();
        files.create_dir(&home.join("other")).unwrap();
        files.write(&home.join("near/read"), b"").unwrap();
        let (send, events) = mpsc::channel();
        let mut watcher = files
            .watcher(Box::new(move |event| {
                for path in event.unwrap().paths {
                    let _ = send.send(path);
                }
            }))
            .unwrap();
        // Waits until a change at `path` is told. Others are returned.
        let wait = |path: &Path| {
            let mut others = Vec::new();
            let until = Instant::now() + Duration::from_secs(10);
            loop {
                let left = until.saturating_duration_since(Instant::now());
                match events.recv_timeout(left) {
                    Ok(told) if told == path => return others,
                    Ok(told) => others.push(told),
                    Err(_) => panic!("no change of {} was told", path.display()),
                }
            }
        };
        let near = home.join("near");
        assert!(
            watcher
                .watch(&home.join("missing"), RecursiveMode::NonRecursive)
                .is_err()
        );
        watcher.watch(&near, RecursiveMode::NonRecursive).unwrap();
        // Neither what is only read, nor what is elsewhere.
        files.read(&near.join("read")).unwrap();
        files.read_dir(&near).unwrap().for_each(drop);
        files.read_dir(&near.join("deep")).unwrap().for_each(drop);
        files.write(&near.join("deep/far"), b"").unwrap();
        files.write(&home.join("other/file"), b"").unwrap();
        files.write(&near.join("file"), b"").unwrap();
        let others = wait(&near.join("file"));
        assert!(others.is_empty(), "{others:?}");
        files
            .rename(&near.join("file"), &near.join("renamed"))
            .unwrap();
        wait(&near.join("renamed"));
        files.remove_file(&near.join("renamed")).unwrap();
        wait(&near.join("renamed"));
        watcher.unwatch(&near).unwrap();
        assert!(watcher.unwatch(&near).is_err());
        watcher.watch(home, RecursiveMode::Recursive).unwrap();
        files.write(&near.join("deep/far"), b"more").unwrap();
        wait(&near.join("deep/far"));
        files
            .open(&near.join("deep/far"))
            .unwrap()
            .set_mode(0o600)
            .unwrap();
        wait(&near.join("deep/far"));
    });
}

#[test]
fn a_moment_is_the_same_time_before_and_after_1970() {
    let epoch = std::time::SystemTime::UNIX_EPOCH;
    for time in [
        epoch,
        epoch + Duration::new(5, 7),
        epoch - Duration::new(5, 7),
        epoch - Duration::from_secs(5),
    ] {
        assert_eq!(std::time::SystemTime::from(Moment::from(time)), time);
    }
    assert!(Moment::from(epoch - Duration::from_nanos(1)) < Moment::from(epoch));
}

/// One change or question of a random sequence.
#[derive(Clone, Debug)]
enum Step {
    Write(PathBuf, Vec<u8>),
    Append(PathBuf, Vec<u8>),
    NewFile(PathBuf),
    NewFolder(PathBuf),
    NewFolders(PathBuf),
    Link(PathBuf, PathBuf),
    RemoveFile(PathBuf),
    RemoveFolder(PathBuf),
    RemoveAll(PathBuf),
    Rename(PathBuf, PathBuf),
    RenameNew(PathBuf, PathBuf),
    Resolve(PathBuf),
    Read(PathBuf),
}

fn path() -> impl Strategy<Value = PathBuf> {
    let part = prop_oneof![4 => Just("a"), 4 => Just("b"), 2 => Just("c"), 1 => Just("..")];
    prop::collection::vec(part, 1..4).prop_map(|parts| parts.iter().collect())
}

fn step() -> impl Strategy<Value = Step> {
    let bytes = || prop::collection::vec(any::<u8>(), 0..6);
    prop_oneof![
        3 => (path(), bytes()).prop_map(|(path, bytes)| Step::Write(path, bytes)),
        1 => (path(), bytes()).prop_map(|(path, bytes)| Step::Append(path, bytes)),
        1 => path().prop_map(Step::NewFile),
        3 => path().prop_map(Step::NewFolder),
        1 => path().prop_map(Step::NewFolders),
        2 => (path(), path()).prop_map(|(target, link)| Step::Link(target, link)),
        1 => path().prop_map(Step::RemoveFile),
        1 => path().prop_map(Step::RemoveFolder),
        1 => path().prop_map(Step::RemoveAll),
        3 => (path(), path()).prop_map(|(from, to)| Step::Rename(from, to)),
        1 => (path(), path()).prop_map(|(from, to)| Step::RenameNew(from, to)),
        1 => path().prop_map(Step::Resolve),
        1 => path().prop_map(Step::Read),
    ]
}

/// What a step gives, with paths below `top` so that two places compare.
fn run(files: &Files, top: &Path, step: &Step) -> String {
    // Deep enough that `..` stays below the top.
    let home = top.join("w/x/y/z");
    let at = |path: &PathBuf| home.join(path);
    let told = |result: std::io::Result<()>| match result {
        Ok(()) => "done".to_owned(),
        Err(error) => format!("{:?} {:?}", error.kind(), error.raw_os_error()),
    };
    match step {
        Step::Write(path, bytes) => told(files.write(&at(path), bytes)),
        Step::Append(path, bytes) => told(
            files
                .open_with(&at(path), Open::append())
                .and_then(|mut file| file.write_all(bytes)),
        ),
        Step::NewFile(path) => told(files.open_with(&at(path), Open::new_file()).map(drop)),
        Step::NewFolder(path) => told(files.create_dir(&at(path))),
        Step::NewFolders(path) => told(files.create_dir_all(&at(path))),
        Step::Link(target, link) => told(files.symlink(target, &at(link))),
        Step::RemoveFile(path) => told(files.remove_file(&at(path))),
        Step::RemoveFolder(path) => told(files.remove_dir(&at(path))),
        Step::RemoveAll(path) => told(files.remove_dir_all(&at(path))),
        Step::Rename(from, to) => told(files.rename(&at(from), &at(to))),
        Step::RenameNew(from, to) => told(files.rename_new(&at(from), &at(to))),
        Step::Resolve(path) => match files.canonicalize(&at(path)) {
            Ok(found) => format!("{}", found.strip_prefix(top).unwrap().display()),
            Err(error) => told(Err(error)),
        },
        Step::Read(path) => match files.read(&at(path)) {
            Ok(bytes) => format!("{bytes:?}"),
            Err(error) => told(Err(error)),
        },
    }
}

/// Everything below a folder, one line each.
fn tree(files: &Files, folder: &Path, shown: &Path, lines: &mut Vec<String>) {
    let mut entries: Vec<_> = files
        .read_dir(folder)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    entries.sort_by(|one, other| one.name.cmp(&other.name));
    for entry in entries {
        let (path, shown) = (folder.join(&entry.name), shown.join(&entry.name));
        let holds = match entry.kind {
            Kind::File => format!("{:?}", files.read(&path).unwrap()),
            Kind::Link => format!("{:?}", files.read_link(&path).unwrap()),
            _ => String::new(),
        };
        lines.push(format!("{} {:?} {holds}", shown.display(), entry.kind));
        if entry.kind == Kind::Folder {
            tree(files, &path, &shown, lines);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 1500, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn memory_answers_as_the_disk_does(steps in prop::collection::vec(step(), 1..25)) {
        let folder = tempfile::tempdir().unwrap();
        let top = folder.path().canonicalize().unwrap();
        let disk: Files = Arc::new(Disk);
        let memory: Files = Arc::new(Memory::new());
        disk.create_dir_all(&top.join("w/x/y/z")).unwrap();
        memory.create_dir_all(Path::new("/w/x/y/z")).unwrap();
        for step in &steps {
            let expected = run(&disk, &top, step);
            let answer = run(&memory, Path::new("/"), step);
            prop_assert_eq!(answer, expected, "at {:?}", step);
        }
        let (mut expected, mut found) = (Vec::new(), Vec::new());
        tree(&disk, &top, Path::new(""), &mut expected);
        tree(&memory, Path::new("/"), Path::new(""), &mut found);
        prop_assert_eq!(found, expected);
    }
}
