//! Document persistence contracts against real temporary files.

use std::{
    fs,
    path::Path,
    sync::{Arc, Once},
};

use retrowork_host::files::{Access, Disk as RealFiles, Files, Guarded};
use retrowork_platform::document_file::{
    self, Baseline, Destination, Disk, DocumentFile, FileError, Replacement, identity,
};

/// The files of this computer.
fn files() -> Files {
    Arc::new(RealFiles)
}

fn open(path: &Path, limit: u64) -> Result<DocumentFile, FileError> {
    DocumentFile::open(&files(), path, limit)
}

/// Files where `change` happens while a text is staged, after the first look at the
/// file that it is to replace.
fn changed_while_staging(change: impl Fn() + Send + Sync + 'static) -> Files {
    let once = Once::new();
    let guard = move |access, path: &Path| {
        let name = path.file_name().unwrap_or_default().as_encoded_bytes();
        if access == Access::Change && name.starts_with(b".tmp") {
            once.call_once(&change);
        }
        Ok(())
    };
    Arc::new(Guarded::new(files(), guard))
}

/// What is known of a file that was just read.
fn baseline(path: &Path, limit: u64) -> Baseline {
    open(path, limit).unwrap().baseline().clone()
}

/// Adds a read-only access rule for one named user; `kind` is `u`, or `d:u` for a directory default.
///
/// The rule names the current user because a user namespace may map no other ID, and the kernel
/// refuses rules for unmapped IDs.
#[cfg(target_os = "linux")]
fn acl(path: &Path, kind: &str) {
    let user = rustix::process::geteuid().as_raw();
    assert!(
        std::process::Command::new("setfacl")
            .args(["-m", &format!("{kind}:{user}:r--")])
            .arg(path)
            .status()
            .expect("setfacl is required for Linux metadata tests")
            .success()
    );
}

#[cfg(target_os = "linux")]
fn attribute(path: &Path, name: &str) -> Result<Vec<u8>, rustix::io::Errno> {
    let file = fs::File::open(path).unwrap();
    let mut bytes = vec![0; 65536];
    let count = rustix::fs::fgetxattr(&file, name, bytes.as_mut_slice())?;
    bytes.truncate(count);
    Ok(bytes)
}

#[cfg(target_os = "linux")]
#[test]
fn saving_preserves_access_acls_extended_attributes_and_ownership() {
    use rustix::process::{getegid, getgroups};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "script", "original");
    let source = fs::File::open(&path).unwrap();
    let mut groups = getgroups().unwrap().into_iter();
    // A group that a user namespace does not map cannot be given to a file.
    groups.find(|group| {
        *group != getegid() && rustix::fs::fchown(&source, None, Some(*group)).is_ok()
    });
    (source.set_permissions(fs::Permissions::from_mode(0o2750))).unwrap();
    acl(&path, "u");
    rustix::fs::fsetxattr(
        &source,
        "user.retrowork-test",
        b"retained",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();
    let metadata = source.metadata().unwrap();
    let original_acl = attribute(&path, "system.posix_acl_access").unwrap();
    let mut document = baseline(&path, 128);
    document.save(&files(), "edited").unwrap();
    let saved = fs::metadata(&path).unwrap();
    assert_eq!(
        (saved.uid(), saved.gid(), saved.mode()),
        (metadata.uid(), metadata.gid(), metadata.mode())
    );
    assert_eq!(
        attribute(&path, "system.posix_acl_access").unwrap(),
        original_acl
    );
    assert_eq!(
        attribute(&path, "user.retrowork-test").unwrap(),
        b"retained"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn replacement_does_not_inherit_new_directory_access_rules() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "script", "original");
    let original_acl = attribute(&path, "system.posix_acl_access");
    acl(directory.path(), "d:u");
    let mut document = baseline(&path, 128);
    document.save(&files(), "edited").unwrap();
    assert_eq!(attribute(&path, "system.posix_acl_access"), original_acl);
}

fn write(directory: &Path, name: &str, text: impl AsRef<[u8]>) -> std::path::PathBuf {
    let path = directory.join(name);
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn saving_preserves_unicode_line_endings_and_independent_snapshots() {
    let directory = tempfile::tempdir().unwrap();
    let original = "\u{feff}fn café() {}\r\n// 🦀\n";
    let path = write(directory.path(), "日本語.rs", original);
    let loaded = open(&path, 1024).unwrap();
    let snapshot = loaded.text();
    assert_eq!(&*snapshot, original);
    assert!(Arc::ptr_eq(&snapshot, &loaded.text()));
    assert_eq!(loaded.path(), path.canonicalize().unwrap());
    let mut file = loaded.baseline().clone();
    let edited = "\u{feff}fn café() { }\r\n// 🦀\n";
    file.save(&files(), edited).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    // It is known as if it had been read.
    assert_eq!(file, baseline(&path, 1024));
    assert_eq!(&*snapshot, original);
    file.save(&files(), "next\n").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "next\n");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn conflicting_external_edits_leave_both_baseline_and_disk_intact() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let mut file = baseline(&path, 128);
    let before = file.clone();
    fs::write(&path, "new").unwrap();
    for attempted in ["mine", "old"] {
        assert!(matches!(
            file.save(&files(), attempted),
            Err(FileError::Conflict)
        ));
        assert_eq!(file, before);
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    }
    let mut reloaded = baseline(&path, 128);
    reloaded.save(&files(), "resolved").unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "resolved");
}

#[test]
fn deleted_files_are_not_silently_recreated() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let mut file = baseline(&path, 128);
    let before = file.clone();
    fs::remove_file(&path).unwrap();
    assert!(matches!(file.save(&files(), "mine"), Err(FileError::Io(_))));
    assert!(!path.exists());
    assert_eq!(file, before);
}

#[test]
fn read_and_save_limits_count_bytes_and_accept_the_exact_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "🦀");
    assert!(matches!(open(&path, 3), Err(FileError::TooLarge(3))));
    let mut file = baseline(&path, 4);
    let before = file.clone();
    assert!(matches!(
        file.save(&files(), "🦀!"),
        Err(FileError::TooLarge(4))
    ));
    assert_eq!(file, before);
    assert_eq!(fs::read_to_string(&path).unwrap(), "🦀");
    file.save(&files(), "four").unwrap();
    let empty = write(directory.path(), "empty", "");
    let mut file = baseline(&empty, 0);
    file.save(&files(), "").unwrap();
    assert!(matches!(
        file.save(&files(), "x"),
        Err(FileError::TooLarge(0))
    ));
}

#[test]
fn invalid_or_nonregular_sources_are_rejected_without_lossy_conversion() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "invalid", [0xff]);
    assert!(matches!(open(&path, 128), Err(FileError::InvalidUtf8)));
    assert!(matches!(
        open(directory.path(), 128),
        Err(FileError::NotRegular)
    ));
    assert!(matches!(
        open(&directory.path().join("missing"), 128),
        Err(FileError::Io(_))
    ));
}

#[test]
fn invalid_or_oversized_external_changes_are_never_overwritten() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let mut file = baseline(&path, 4);
    let before = file.clone();
    for bytes in [&[0xff][..], b"larger"] {
        fs::write(&path, bytes).unwrap();
        assert!(file.save(&files(), "mine").is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(file, before);
    }
}

#[cfg(unix)]
#[test]
fn save_preserves_permission_bits_and_rejects_readonly_files() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "script", "old");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
    let mut file = baseline(&path, 128);
    file.save(&files(), "new").unwrap();
    let saved = file.clone();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o750
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o440)).unwrap();
    assert!(open(&path, 128).unwrap().is_read_only());
    assert!(matches!(
        file.save(&files(), "mine"),
        Err(FileError::ReadOnly)
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    assert_eq!(file, saved);
}

#[cfg(unix)]
#[test]
fn unchanged_saves_do_not_replace_the_file() {
    use std::os::unix::fs::MetadataExt;
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let inode = fs::metadata(&path).unwrap().ino();
    let mut file = baseline(&path, 128);
    file.save(&files(), "old").unwrap();
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
}

#[cfg(unix)]
#[test]
fn symlink_aliases_resolve_on_open_and_replaced_targets_are_rejected() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let alias = directory.path().join("alias");
    symlink(&path, &alias).unwrap();
    let mut file = baseline(&alias, 128);
    file.save(&files(), "new").unwrap();
    assert!(fs::symlink_metadata(alias).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    let other = write(directory.path(), "other", "new");
    fs::remove_file(&path).unwrap();
    symlink(&other, &path).unwrap();
    assert!(matches!(
        file.save(&files(), "mine"),
        Err(FileError::NotRegular)
    ));
    assert_eq!(fs::read_to_string(other).unwrap(), "new");
}

#[cfg(unix)]
#[test]
fn saving_does_not_silently_sever_hard_links() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let alias = directory.path().join("alias");
    fs::hard_link(&path, &alias).unwrap();
    let mut file = baseline(&path, 128);
    assert!(matches!(
        file.save(&files(), "new"),
        Err(FileError::HardLinks)
    ));
    assert_eq!(fs::read_to_string(alias).unwrap(), "old");
    assert_eq!(fs::read_to_string(path).unwrap(), "old");
}

#[test]
fn save_as_publishes_a_new_file_without_changing_the_original() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.rs");
    fs::write(&original, "original").unwrap();
    let mut file = baseline(&original, 64);
    let destination = document_file::new_path(&files(), &directory.path().join("copy.rs")).unwrap();
    file.save_as(&files(), &destination, "changed\r\n🦀")
        .unwrap();
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
    assert_eq!(fs::read_to_string(&destination).unwrap(), "changed\r\n🦀");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode(&destination), mode(&original), "the usual rights");
    }
    assert_eq!(file.path(), destination);
    file.save(&files(), "next").unwrap();
    assert_eq!(fs::read_to_string(&destination).unwrap(), "next");
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
}

#[test]
fn a_new_file_has_all_of_its_text_or_is_not_there() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("new.toml");
    let disk = Guarded::disk();
    let files: Files = Arc::new(disk.clone());
    let create = || document_file::create(&files, &path, "all of it\n");
    let full = std::sync::Mutex::new(true);
    disk.set_guard(move |access, path| {
        // The first write into an open file finds the disk full.
        let is_write = access == Access::Change && path.is_file();
        if is_write && std::mem::take(&mut *full.lock().unwrap()) {
            return Err(std::io::ErrorKind::StorageFull.into());
        }
        Ok(())
    });
    assert!(create().is_err());
    assert_eq!(names(folder.path()), [""; 0]);
    create().unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "all of it\n");
    assert!(create().is_err(), "it is there already");
    assert_eq!(names(folder.path()), ["new.toml"]);
}

#[test]
fn save_as_refuses_existing_entries_and_failed_creation_preserves_the_baseline() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.rs");
    fs::write(&original, "original").unwrap();
    let mut file = baseline(&original, 8);
    let before = file.clone();
    let destination = document_file::new_path(&files(), &directory.path().join("copy.rs")).unwrap();
    fs::write(&destination, "external").unwrap();
    assert!(matches!(
        file.save_as(&files(), &destination, "mine"),
        Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists
    ));
    assert_eq!(fs::read_to_string(&destination).unwrap(), "external");
    assert_eq!(file.path(), original);
    assert_eq!(file, before);
    assert!(document_file::new_path(&files(), directory.path()).is_err());
    assert!(document_file::new_path(&files(), &directory.path().join("missing/copy.rs")).is_err());
    let fresh = document_file::new_path(&files(), &directory.path().join("too-large.rs")).unwrap();
    assert!(file.save_as(&files(), &fresh, "too large").is_err());
    assert!(!fresh.exists());
    #[cfg(unix)]
    {
        let link = directory.path().join("link.rs");
        std::os::unix::fs::symlink("missing.rs", &link).unwrap();
        assert!(file.save_as(&files(), &link, "mine").is_err());
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert!(!directory.path().join("missing.rs").exists());
    }
}

#[test]
fn disk_reads_classify_what_the_path_holds() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "source.rs", "text");
    let Disk::Present(file) = Disk::read(&files(), &path, 16, None) else {
        panic!("a regular file is present")
    };
    assert_eq!(&*file.text(), "text");
    assert!(matches!(
        Disk::read(&files(), &directory.path().join("gone.rs"), 16, None),
        Disk::Missing
    ));
    // The text only comes along when it is not the known one.
    let known = Some(*file.digest());
    let same = Disk::read(&files(), &path, 16, known.as_ref());
    assert!(matches!(same, Disk::Same(found) if found == *file.baseline()));
    fs::write(&path, "news").unwrap();
    let other = Disk::read(&files(), &path, 16, known.as_ref());
    assert!(matches!(other, Disk::Present(found) if &*found.text() == "news"));
    let Disk::Unreadable(reason, _) = Disk::read(&files(), &path, 3, None) else {
        panic!("a file over the limit is unreadable")
    };
    assert!(reason.contains("larger than"));
    assert!(matches!(
        Disk::read(&files(), directory.path(), 16, None),
        Disk::Unreadable(..)
    ));
}

#[cfg(unix)]
#[test]
fn identity_maps_supported_aliases_to_one_path_and_keeps_others_apart() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("b.txt"), "b").unwrap();
    symlink(&root, root.join("link")).unwrap();
    symlink(root.join("a.txt"), root.join("a-link")).unwrap();
    let a = root.join("a.txt");
    for alias in [
        root.join("sub/../a.txt"),
        root.join("./a.txt"),
        root.join("link/link/a.txt"),
        root.join("a-link"),
    ] {
        assert_eq!(identity(&files(), &alias), a, "{}", alias.display());
    }
    assert_ne!(identity(&files(), &root.join("b.txt")), a);
    assert_ne!(identity(&files(), &root.join("link/b.txt")), a);

    let missing = root.join("link/gone.txt");
    assert_eq!(identity(&files(), &missing), root.join("gone.txt"));
    let no_directory = root.join("none/gone.txt");
    assert_eq!(identity(&files(), &no_directory), no_directory);
    assert_eq!(identity(&files(), Path::new("/")), Path::new("/"));
}

#[cfg(unix)]
#[test]
fn identity_leaves_dangling_symlinks_and_hard_links_as_separate_files() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::hard_link(root.join("a.txt"), root.join("hard.txt")).unwrap();
    assert_ne!(
        identity(&files(), &root.join("hard.txt")),
        identity(&files(), &root.join("a.txt"))
    );
    symlink(root.join("later.txt"), root.join("dangling")).unwrap();
    assert_eq!(
        identity(&files(), &root.join("dangling")),
        root.join("dangling")
    );
}

#[test]
fn identity_resolves_relative_names_against_the_current_directory() {
    let resolved = identity(&files(), Path::new("missing-relative-name"));
    assert!(resolved.is_absolute());
    assert!(resolved.ends_with("missing-relative-name"));
}

/// The replacement offered for the existing file at `path`.
fn existing(path: &Path) -> Replacement {
    match Destination::inspect(&files(), path) {
        Ok(Destination::Existing(replacement)) => replacement,
        other => panic!("{}: {other:?}", path.display()),
    }
}

/// A directory holding `original.rs`, loaded as a document, and `target.rs`.
fn overwrite_fixture() -> (tempfile::TempDir, Baseline, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let original = write(directory.path(), "original.rs", "original");
    let target = write(directory.path(), "target.rs", "target");
    let file = baseline(&original, 64);
    let target = fs::canonicalize(target).unwrap();
    (directory, file, target)
}

/// The names in `directory`, to prove that no temporary file stays behind.
fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn inspecting_a_destination_tells_new_files_from_existing_ones_without_writing() {
    let (directory, _, target) = overwrite_fixture();
    let fresh = directory.path().join("fresh.rs");
    let Ok(Destination::New(path)) = Destination::inspect(&files(), &fresh) else {
        panic!("nothing exists there")
    };
    assert_eq!(
        path,
        directory.path().canonicalize().unwrap().join("fresh.rs")
    );
    let destination =
        Destination::inspect(&files(), &directory.path().join("./target.rs")).unwrap();
    assert_eq!(destination.path(), target);
    assert_eq!(existing(&target).path(), target);
    assert_eq!(fs::read_to_string(&target).unwrap(), "target");
    assert_eq!(names(directory.path()), ["original.rs", "target.rs"]);
    assert!(matches!(
        Destination::inspect(&files(), &directory.path().join("missing/new.rs")),
        Err(FileError::Io(_))
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn overwriting_replaces_the_target_atomically_and_keeps_its_metadata() {
    use std::os::unix::fs::PermissionsExt;
    use std::{io::Read as _, os::unix::fs::MetadataExt};
    let (directory, mut file, target) = overwrite_fixture();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o751)).unwrap();
    acl(&target, "u");
    let held = fs::File::open(&target).unwrap();
    rustix::fs::fsetxattr(
        &held,
        "user.retrowork-test",
        b"retained",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();
    let before = held.metadata().unwrap();
    let access = attribute(&target, "system.posix_acl_access").unwrap();

    file.overwrite(&files(), &existing(&target), "mine\r\n🦀")
        .unwrap();

    assert_eq!(fs::read_to_string(&target).unwrap(), "mine\r\n🦀");
    let after = fs::metadata(&target).unwrap();
    assert_eq!(
        (after.uid(), after.gid(), after.mode()),
        (before.uid(), before.gid(), before.mode())
    );
    assert_eq!(
        attribute(&target, "system.posix_acl_access").unwrap(),
        access
    );
    assert_eq!(
        attribute(&target, "user.retrowork-test").unwrap(),
        b"retained"
    );
    // A rename published a new file; a reader of the old one still sees all of it.
    assert_ne!(after.ino(), before.ino());
    let mut old = String::new();
    (&held).read_to_string(&mut old).unwrap();
    assert_eq!(old, "target");
    assert_eq!(names(directory.path()), ["original.rs", "target.rs"]);

    // The baseline moved: later saves go to the target.
    assert_eq!(file.path(), target);
    assert_eq!(file, baseline(&target, 64));
    file.save(&files(), "next").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "next");
    assert_eq!(
        fs::read_to_string(directory.path().join("original.rs")).unwrap(),
        "original"
    );
}

#[test]
fn overwriting_accepts_targets_that_are_not_documents() {
    let (directory, mut file, _) = overwrite_fixture();
    let binary = write(directory.path(), "binary", [0xff_u8; 200]);
    let binary = fs::canonicalize(binary).unwrap();
    file.overwrite(&files(), &existing(&binary), "text")
        .unwrap();
    assert_eq!(fs::read_to_string(&binary).unwrap(), "text");
    let own = file.path().to_owned();
    file.overwrite(&files(), &existing(&own), "again").unwrap();
    assert_eq!(fs::read_to_string(&own).unwrap(), "again");
    assert!(matches!(
        file.overwrite(&files(), &existing(&own), &"x".repeat(65)),
        Err(FileError::TooLarge(64))
    ));
    assert_eq!(fs::read_to_string(&own).unwrap(), "again");
}

#[test]
fn overwriting_a_hard_link_replaces_only_the_chosen_name() {
    let (directory, mut file, target) = overwrite_fixture();
    let sibling = directory.path().join("sibling.rs");
    fs::hard_link(&target, &sibling).unwrap();
    let original = file.path().to_owned();

    file.overwrite(&files(), &existing(&target), "mine")
        .unwrap();

    assert_eq!(file.path(), target);
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    assert_eq!(fs::read_to_string(&sibling).unwrap(), "target");
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
}

#[cfg(unix)]
#[test]
fn a_target_that_changed_after_inspection_is_not_overwritten() {
    use std::os::unix::fs::{FileExt as _, PermissionsExt, symlink};
    /// Rewrites the target in place without another size or time.
    fn rewrite_unseen(target: &Path) {
        let file = fs::OpenOptions::new().write(true).open(target).unwrap();
        let before = file.metadata().unwrap().modified().unwrap();
        file.write_all_at(b"X", 5).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(before))
            .unwrap();
        assert_eq!(file.metadata().unwrap().modified().unwrap(), before);
    }
    /// What happens to the target, and what the path must hold after it.
    type Change = (&'static str, fn(&Path), Option<&'static str>);
    let changes: [Change; 9] = [
        (
            "rewritten",
            |target| fs::write(target, "other writer").unwrap(),
            Some("other writer"),
        ),
        (
            "same size",
            |target| fs::write(target, "TARGET").unwrap(),
            Some("TARGET"),
        ),
        ("same size and time", rewrite_unseen, Some("targeX")),
        (
            "grown",
            |target| {
                let grown = fs::OpenOptions::new().append(true).open(target);
                std::io::Write::write_all(&mut grown.unwrap(), b" grown").unwrap();
            },
            Some("target grown"),
        ),
        (
            "replaced by an equal file",
            |target| {
                let temporary = target.with_extension("tmp");
                fs::write(&temporary, "target").unwrap();
                fs::rename(&temporary, target).unwrap();
            },
            Some("target"),
        ),
        (
            "made read-only",
            |target| fs::set_permissions(target, fs::Permissions::from_mode(0o400)).unwrap(),
            Some("target"),
        ),
        (
            "replaced by a symlink",
            |target| {
                fs::remove_file(target).unwrap();
                symlink("original.rs", target).unwrap();
            },
            Some("original"),
        ),
        (
            "replaced by a directory",
            |target| {
                fs::remove_file(target).unwrap();
                fs::create_dir(target).unwrap();
            },
            None,
        ),
        ("removed", |target| fs::remove_file(target).unwrap(), None),
    ];
    for (name, change, left) in changes {
        for is_staging in [false, true] {
            let (directory, mut file, target) = overwrite_fixture();
            let before = file.clone();
            let replacement = existing(&target);
            let files = if is_staging {
                let target = target.clone();
                changed_while_staging(move || change(&target))
            } else {
                change(&target);
                files()
            };
            let result = file.overwrite(&files, &replacement, "mine");
            let name = format!("{name}, while staging: {is_staging}");
            assert!(
                matches!(result, Err(FileError::DestinationChanged)),
                "{name}: {result:?}"
            );
            assert_eq!(fs::read_to_string(&target).ok().as_deref(), left, "{name}");
            assert!(
                (names(directory.path()).iter())
                    .all(|name| name == "original.rs" || name == "target.rs"),
                "{name}: {:?}",
                names(directory.path())
            );
            assert_eq!(file, before, "{name}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_file_that_changes_during_its_save_keeps_the_change() {
    type Change = fn(&Path);
    let changes: [(&str, Change); 3] = [
        ("theirs", |path| fs::write(path, "theirs").unwrap()),
        ("old", |path| {
            // Another file with the same text.
            let temporary = path.with_extension("tmp");
            fs::write(&temporary, "old").unwrap();
            fs::rename(&temporary, path).unwrap();
        }),
        ("", |path| fs::remove_file(path).unwrap()),
    ];
    for (left, change) in changes {
        let directory = tempfile::tempdir().unwrap();
        let path = write(directory.path(), "main.rs", "old");
        let mut file = baseline(&path, 64);
        let before = file.clone();
        let changed = path.clone();
        let files = changed_while_staging(move || change(&changed));
        let result = file.save(&files, "mine");
        assert!(result.is_err(), "{left}: {result:?}");
        assert_eq!(fs::read_to_string(&path).unwrap_or_default(), left);
        assert_eq!(names(directory.path()).len(), usize::from(!left.is_empty()));
        assert_eq!(file, before);
    }
}

#[cfg(unix)]
#[test]
fn a_target_that_only_its_metadata_tells_about_is_not_mistaken() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    let (directory, mut file, target) = overwrite_fixture();
    let write_only = fs::Permissions::from_mode(0o200);
    fs::set_permissions(&target, write_only.clone()).unwrap();
    let before = file.clone();
    let replacement = existing(&target);
    // Another file with the same size, time and permissions.
    let other = write(directory.path(), "other.rs", "TARGET");
    let time = fs::metadata(&target).unwrap().modified().unwrap();
    let opened = fs::OpenOptions::new().write(true).open(&other).unwrap();
    (opened.set_times(fs::FileTimes::new().set_modified(time))).unwrap();
    fs::set_permissions(&other, write_only).unwrap();
    fs::rename(&other, &target).unwrap();
    assert!(matches!(
        file.overwrite(&files(), &replacement, "mine"),
        Err(FileError::DestinationChanged)
    ));
    assert_eq!(file, before);

    file.overwrite(&files(), &existing(&target), "mine")
        .unwrap();
    let metadata = fs::metadata(&target).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o200);
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    assert_eq!(names(directory.path()), ["original.rs", "target.rs"]);
}

/// Saves over a file that has permissions and an attribute, while the first change
/// of the new file's properties fails with `error`.
#[cfg(target_os = "linux")]
fn save_without_properties(
    overwrites: bool,
    error: rustix::io::Errno,
) -> (tempfile::TempDir, Result<(), FileError>) {
    use std::os::unix::fs::PermissionsExt;
    let (directory, mut file, target) = overwrite_fixture();
    if !overwrites {
        file = baseline(&target, 64);
    }
    fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
    let opened = fs::File::open(&target).unwrap();
    let flags = rustix::fs::XattrFlags::empty();
    rustix::fs::fsetxattr(&opened, "user.retrowork-test", b"retained", flags).unwrap();
    let once = Once::new();
    let files: Files = Arc::new(Guarded::new(files(), move |access, _| {
        let mut result = Ok(());
        if access == Access::Properties {
            once.call_once(|| result = Err(error.into()));
        }
        result
    }));
    let result = if overwrites {
        file.overwrite(&files, &existing(&target), "edited")
    } else {
        file.save(&files, "edited")
    };
    assert_eq!(names(directory.path()), ["original.rs", "target.rs"]);
    (directory, result)
}

#[cfg(target_os = "linux")]
#[test]
fn saving_skips_properties_that_are_not_supported_and_fails_for_other_reasons() {
    use rustix::io::Errno;
    use std::os::unix::fs::PermissionsExt;
    for overwrites in [false, true] {
        let (directory, result) = save_without_properties(overwrites, Errno::NOTSUP);
        result.unwrap();
        let target = directory.path().join("target.rs");
        assert_eq!(fs::read_to_string(&target).unwrap(), "edited");
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            attribute(&target, "user.retrowork-test").unwrap(),
            b"retained"
        );
        for errno in [Errno::ACCESS, Errno::INVAL, Errno::IO] {
            let (directory, result) = save_without_properties(overwrites, errno);
            assert!(matches!(result, Err(FileError::Metadata(error))
                if error.raw_os_error() == Some(errno.raw_os_error())));
            let left = fs::read_to_string(directory.path().join("target.rs"));
            assert_eq!(left.unwrap(), "target");
        }
    }
}

#[cfg(unix)]
#[test]
fn destinations_that_cannot_be_replaced_are_refused_with_a_reason() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let (directory, _, target) = overwrite_fixture();
    let refused = |name: &str| {
        Destination::inspect(&files(), &directory.path().join(name))
            .expect_err(name)
            .to_string()
    };
    symlink("target.rs", directory.path().join("link")).unwrap();
    symlink("missing", directory.path().join("dangling")).unwrap();
    assert_eq!(refused("link"), "it is a symbolic link");
    assert_eq!(refused("dangling"), "it is a symbolic link");
    fs::create_dir(directory.path().join("folder")).unwrap();
    assert_eq!(refused("folder"), "it is a directory");
    let _socket = std::os::unix::net::UnixListener::bind(directory.path().join("socket")).unwrap();
    assert_eq!(refused("socket"), "not a regular file");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).unwrap();
    assert_eq!(refused("target.rs"), "file is read-only");
    // Others may write it, but its owner, this process, may not.
    if !rustix::process::geteuid().is_root() {
        fs::set_permissions(&target, fs::Permissions::from_mode(0o466)).unwrap();
        assert_eq!(refused("target.rs"), "file is read-only");
    }
    assert_eq!(fs::read_to_string(&target).unwrap(), "target");
}

#[test]
fn file_rename_rejects_collisions_and_read_only_sources_without_moving_either_entry() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path().canonicalize().unwrap();
    let source = directory.join("main.rs");
    let destination = directory.join("renamed.rs");
    fs::write(&source, "source").unwrap();
    fs::write(&destination, "destination").unwrap();
    let file = baseline(&source, 64);
    assert!(matches!(
        document_file::rename(&files(), &source, &destination, vec![file.clone()]),
        Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists
    ));
    assert_eq!(fs::read_to_string(&source).unwrap(), "source");
    assert_eq!(fs::read_to_string(&destination).unwrap(), "destination");

    fs::remove_file(&destination).unwrap();
    let writable = fs::metadata(&source).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&source, read_only).unwrap();
    assert!(matches!(
        document_file::rename(&files(), &source, &destination, Vec::new()),
        Err(FileError::ReadOnly)
    ));
    assert!(!destination.exists());

    fs::set_permissions(&source, writable).unwrap();
    fs::write(&source, "revised").unwrap();
    assert!(matches!(
        document_file::rename(&files(), &source, &destination, vec![file]),
        Err(FileError::Conflict)
    ));
    assert!(!destination.exists());
    assert!(
        document_file::rename(&files(), &source, &destination, Vec::new())
            .unwrap()
            .is_empty()
    );
    assert_eq!(fs::read_to_string(&destination).unwrap(), "revised");
    assert!(!source.exists());

    let alias = directory.join("alias.rs");
    fs::hard_link(&destination, &alias).unwrap();
    let file = baseline(&destination, 64);
    let identity = file.file_identity();
    let moved = document_file::rename(&files(), &destination, &source, vec![file])
        .unwrap()
        .remove(0);
    assert_eq!(moved.path(), source);
    assert_eq!(moved.file_identity(), identity);
    assert_eq!(moved, baseline(&source, 64));
    assert_eq!(fs::read_to_string(&alias).unwrap(), "revised");
    assert!(!destination.exists());
}
