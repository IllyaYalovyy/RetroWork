//! Document persistence contracts against real temporary files.

use std::{fs, path::Path, sync::Arc};

use retrowork_platform::document_file::{Destination, Disk, DocumentFile, FileError, Replacement};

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
    use std::os::unix::fs::MetadataExt;
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "script", "original");
    acl(&path, "u");
    let source = fs::File::open(&path).unwrap();
    rustix::fs::fsetxattr(
        &source,
        "user.retrowork-test",
        b"retained",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();
    let metadata = source.metadata().unwrap();
    let original_acl = attribute(&path, "system.posix_acl_access").unwrap();
    let mut document = DocumentFile::open(&path, 128).unwrap();
    document.save(Arc::from("edited")).unwrap();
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
    let mut document = DocumentFile::open(&path, 128).unwrap();
    document.save(Arc::from("edited")).unwrap();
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
    let mut file = DocumentFile::open(&path, 1024).unwrap();
    let snapshot = file.text();
    assert_eq!(&*snapshot, original);
    assert!(Arc::ptr_eq(&snapshot, &file.text()));
    assert_eq!(file.path(), path.canonicalize().unwrap());
    let edited: Arc<str> = Arc::from("\u{feff}fn café() { }\r\n// 🦀\n");
    file.save(edited.clone()).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), &*edited);
    assert!(Arc::ptr_eq(&edited, &file.text()));
    assert_eq!(&*snapshot, original);
    file.save(Arc::from("next\n")).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "next\n");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn conflicting_external_edits_leave_both_baseline_and_disk_intact() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let mut file = DocumentFile::open(&path, 128).unwrap();
    fs::write(&path, "new").unwrap();
    for attempted in ["mine", "old"] {
        assert!(matches!(
            file.save(Arc::from(attempted)),
            Err(FileError::Conflict)
        ));
        assert_eq!(&*file.text(), "old");
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    }
    let mut reloaded = DocumentFile::open(&path, 128).unwrap();
    reloaded.save(Arc::from("resolved")).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "resolved");
}

#[test]
fn deleted_files_are_not_silently_recreated() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let mut file = DocumentFile::open(&path, 128).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        file.save(Arc::from("mine")),
        Err(FileError::Io(_))
    ));
    assert!(!path.exists());
    assert_eq!(&*file.text(), "old");
}

#[test]
fn read_and_save_limits_count_bytes_and_accept_the_exact_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "🦀");
    assert!(matches!(
        DocumentFile::open(&path, 3),
        Err(FileError::TooLarge(3))
    ));
    let mut file = DocumentFile::open(&path, 4).unwrap();
    assert!(matches!(
        file.save(Arc::from("🦀!")),
        Err(FileError::TooLarge(4))
    ));
    assert_eq!(&*file.text(), "🦀");
    assert_eq!(fs::read_to_string(&path).unwrap(), "🦀");
    file.save(Arc::from("four")).unwrap();
    let empty = write(directory.path(), "empty", "");
    let mut file = DocumentFile::open(&empty, 0).unwrap();
    file.save(Arc::from("")).unwrap();
    assert!(matches!(
        file.save(Arc::from("x")),
        Err(FileError::TooLarge(0))
    ));
}

#[test]
fn invalid_or_nonregular_sources_are_rejected_without_lossy_conversion() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "invalid", [0xff]);
    assert!(matches!(
        DocumentFile::open(&path, 128),
        Err(FileError::InvalidUtf8)
    ));
    assert!(matches!(
        DocumentFile::open(directory.path(), 128),
        Err(FileError::NotRegular)
    ));
    assert!(matches!(
        DocumentFile::open(directory.path().join("missing"), 128),
        Err(FileError::Io(_))
    ));
}

#[test]
fn invalid_or_oversized_external_changes_are_never_overwritten() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let mut file = DocumentFile::open(&path, 4).unwrap();
    for bytes in [&[0xff][..], b"larger"] {
        fs::write(&path, bytes).unwrap();
        assert!(file.save(Arc::from("mine")).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(&*file.text(), "old");
    }
}

#[cfg(unix)]
#[test]
fn save_preserves_permission_bits_and_rejects_readonly_files() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "script", "old");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
    let mut file = DocumentFile::open(&path, 128).unwrap();
    file.save(Arc::from("new")).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o750
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o440)).unwrap();
    assert!(DocumentFile::open(&path, 128).unwrap().is_read_only());
    assert!(matches!(
        file.save(Arc::from("mine")),
        Err(FileError::ReadOnly)
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    assert_eq!(&*file.text(), "new");
}

#[cfg(unix)]
#[test]
fn unchanged_saves_do_not_replace_the_file() {
    use std::os::unix::fs::MetadataExt;
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "main.rs", "old");
    let inode = fs::metadata(&path).unwrap().ino();
    let mut file = DocumentFile::open(&path, 128).unwrap();
    file.save(Arc::from("old")).unwrap();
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
    let mut file = DocumentFile::open(&alias, 128).unwrap();
    file.save(Arc::from("new")).unwrap();
    assert!(fs::symlink_metadata(alias).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    let other = write(directory.path(), "other", "new");
    fs::remove_file(&path).unwrap();
    symlink(&other, &path).unwrap();
    assert!(matches!(
        file.save(Arc::from("mine")),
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
    let mut file = DocumentFile::open(&path, 128).unwrap();
    assert!(matches!(
        file.save(Arc::from("new")),
        Err(FileError::HardLinks)
    ));
    assert_eq!(fs::read_to_string(alias).unwrap(), "old");
    assert_eq!(fs::read_to_string(path).unwrap(), "old");
}

#[test]
fn save_as_publishes_a_new_file_without_changing_the_original() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.rs");
    std::fs::write(&original, "original").unwrap();
    let mut file = DocumentFile::open(&original, 64).unwrap();
    let destination = DocumentFile::new_path(&directory.path().join("copy.rs")).unwrap();
    file.save_as(&destination, std::sync::Arc::from("changed\r\n🦀"))
        .unwrap();
    assert_eq!(std::fs::read_to_string(&original).unwrap(), "original");
    assert_eq!(
        std::fs::read_to_string(&destination).unwrap(),
        "changed\r\n🦀"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&destination).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    assert_eq!(file.path(), destination);
    file.save(std::sync::Arc::from("next")).unwrap();
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), "next");
    assert_eq!(std::fs::read_to_string(&original).unwrap(), "original");
}

#[test]
fn save_as_refuses_existing_entries_and_failed_creation_preserves_the_baseline() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.rs");
    std::fs::write(&original, "original").unwrap();
    let mut file = DocumentFile::open(&original, 8).unwrap();
    let destination = DocumentFile::new_path(&directory.path().join("copy.rs")).unwrap();
    std::fs::write(&destination, "external").unwrap();
    assert!(matches!(
        file.save_as(&destination, std::sync::Arc::from("mine")),
        Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists
    ));
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), "external");
    assert_eq!(file.path(), original);
    assert_eq!(&*file.text(), "original");
    assert!(DocumentFile::new_path(directory.path()).is_err());
    assert!(DocumentFile::new_path(&directory.path().join("missing/copy.rs")).is_err());
    let fresh = DocumentFile::new_path(&directory.path().join("too-large.rs")).unwrap();
    assert!(
        file.save_as(&fresh, std::sync::Arc::from("too large"))
            .is_err()
    );
    assert!(!fresh.exists());
    #[cfg(unix)]
    {
        let link = directory.path().join("link.rs");
        std::os::unix::fs::symlink("missing.rs", &link).unwrap();
        assert!(file.save_as(&link, std::sync::Arc::from("mine")).is_err());
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert!(!directory.path().join("missing.rs").exists());
    }
}

#[test]
fn disk_reads_classify_what_the_path_holds() {
    let directory = tempfile::tempdir().unwrap();
    let path = write(directory.path(), "source.rs", "text");
    let Disk::Present(file) = Disk::read(&path, 16) else {
        panic!("a regular file is present")
    };
    assert_eq!(&*file.text(), "text");
    assert!(matches!(
        Disk::read(&directory.path().join("gone.rs"), 16),
        Disk::Missing
    ));
    let Disk::Unreadable(reason, _) = Disk::read(&path, 3) else {
        panic!("a file over the limit is unreadable")
    };
    assert!(reason.contains("larger than"));
    assert!(matches!(
        Disk::read(directory.path(), 16),
        Disk::Unreadable(..)
    ));
}

#[cfg(unix)]
#[test]
fn identity_maps_supported_aliases_to_one_path_and_keeps_others_apart() {
    use retrowork_platform::document_file::identity;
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
        assert_eq!(identity(&alias), a, "{}", alias.display());
    }
    assert_ne!(identity(&root.join("b.txt")), a);
    assert_ne!(identity(&root.join("link/b.txt")), a);

    let missing = root.join("link/gone.txt");
    assert_eq!(identity(&missing), root.join("gone.txt"));
    let no_directory = root.join("none/gone.txt");
    assert_eq!(identity(&no_directory), no_directory);
    assert_eq!(identity(Path::new("/")), Path::new("/"));
}

#[cfg(unix)]
#[test]
fn identity_leaves_dangling_symlinks_and_hard_links_as_separate_files() {
    use retrowork_platform::document_file::identity;
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::hard_link(root.join("a.txt"), root.join("hard.txt")).unwrap();
    assert_ne!(
        identity(&root.join("hard.txt")),
        identity(&root.join("a.txt"))
    );
    symlink(root.join("later.txt"), root.join("dangling")).unwrap();
    assert_eq!(identity(&root.join("dangling")), root.join("dangling"));
}

#[test]
fn identity_resolves_relative_names_against_the_current_directory() {
    use retrowork_platform::document_file::identity;
    let resolved = identity(Path::new("missing-relative-name"));
    assert!(resolved.is_absolute());
    assert!(resolved.ends_with("missing-relative-name"));
}

/// The replacement offered for the existing file at `path`.
fn existing(path: &Path) -> Replacement {
    match Destination::inspect(path) {
        Ok(Destination::Existing(replacement)) => replacement,
        other => panic!("{}: {other:?}", path.display()),
    }
}

/// A directory holding `original.rs`, loaded as a document, and `target.rs`.
fn overwrite_fixture() -> (tempfile::TempDir, DocumentFile, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let original = write(directory.path(), "original.rs", "original");
    let target = write(directory.path(), "target.rs", "target");
    let file = DocumentFile::open(original, 64).unwrap();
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
    let Ok(Destination::New(path)) = Destination::inspect(&fresh) else {
        panic!("nothing exists there")
    };
    assert_eq!(
        path,
        directory.path().canonicalize().unwrap().join("fresh.rs")
    );
    let destination = Destination::inspect(&directory.path().join("./target.rs")).unwrap();
    assert_eq!(destination.path(), target);
    assert_eq!(existing(&target).path(), target);
    assert_eq!(fs::read_to_string(&target).unwrap(), "target");
    assert_eq!(names(directory.path()), ["original.rs", "target.rs"]);
    assert!(matches!(
        Destination::inspect(&directory.path().join("missing/new.rs")),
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

    file.overwrite(&existing(&target), Arc::from("mine\r\n🦀"))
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
    assert_eq!(&*file.text(), "mine\r\n🦀");
    file.save(Arc::from("next")).unwrap();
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
    file.overwrite(&existing(&binary), Arc::from("text"))
        .unwrap();
    assert_eq!(fs::read_to_string(&binary).unwrap(), "text");
    let own = file.path().to_owned();
    file.overwrite(&existing(&own), Arc::from("again")).unwrap();
    assert_eq!(fs::read_to_string(&own).unwrap(), "again");
    assert!(matches!(
        file.overwrite(&existing(&own), "x".repeat(65).into()),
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

    file.overwrite(&existing(&target), Arc::from("mine"))
        .unwrap();

    assert_eq!(file.path(), target);
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    assert_eq!(fs::read_to_string(&sibling).unwrap(), "target");
    assert_eq!(fs::read_to_string(&original).unwrap(), "original");
}

#[cfg(unix)]
#[test]
fn a_target_that_changed_after_inspection_is_not_overwritten() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    /// Changes the target and returns what the path must still hold.
    type Change = fn(&Path) -> Option<&'static str>;
    let changes: [(&str, Change); 8] = [
        ("rewritten", |target| {
            fs::write(target, "other writer").unwrap();
            Some("other writer")
        }),
        ("same size", |target| {
            fs::write(target, "TARGET").unwrap();
            Some("TARGET")
        }),
        ("grown", |target| {
            let grown = fs::OpenOptions::new().append(true).open(target);
            std::io::Write::write_all(&mut grown.unwrap(), b" grown").unwrap();
            Some("target grown")
        }),
        ("replaced by an equal file", |target| {
            let temporary = target.with_extension("tmp");
            fs::write(&temporary, "target").unwrap();
            fs::rename(&temporary, target).unwrap();
            Some("target")
        }),
        ("made read-only", |target| {
            fs::set_permissions(target, fs::Permissions::from_mode(0o400)).unwrap();
            Some("target")
        }),
        ("replaced by a symlink", |target| {
            fs::remove_file(target).unwrap();
            symlink("original.rs", target).unwrap();
            Some("original")
        }),
        ("replaced by a directory", |target| {
            fs::remove_file(target).unwrap();
            fs::create_dir(target).unwrap();
            None
        }),
        ("removed", |target| {
            fs::remove_file(target).unwrap();
            None
        }),
    ];
    for (name, change) in changes {
        let (directory, mut file, target) = overwrite_fixture();
        let replacement = existing(&target);
        let left = change(&target);
        let result = file.overwrite(&replacement, Arc::from("mine"));
        assert!(
            matches!(result, Err(FileError::DestinationChanged)),
            "{name}: {result:?}"
        );
        assert_eq!(fs::read_to_string(&target).ok().as_deref(), left, "{name}");
        assert!(
            names(directory.path())
                .iter()
                .all(|name| name == "original.rs" || name == "target.rs"),
            "{name}: {:?}",
            names(directory.path())
        );
        assert_eq!(&*file.text(), "original", "{name}");
        assert!(file.path().ends_with("original.rs"), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn destinations_that_cannot_be_replaced_are_refused_with_a_reason() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let (directory, _, target) = overwrite_fixture();
    let refused = |name: &str| {
        Destination::inspect(&directory.path().join(name))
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
    let file = DocumentFile::open(&source, 64).unwrap();
    assert!(matches!(
        DocumentFile::rename(&source, &destination, vec![file.clone()]),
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
        DocumentFile::rename(&source, &destination, Vec::new()),
        Err(FileError::ReadOnly)
    ));
    assert!(!destination.exists());

    fs::set_permissions(&source, writable).unwrap();
    fs::write(&source, "revised").unwrap();
    assert!(matches!(
        DocumentFile::rename(&source, &destination, vec![file]),
        Err(FileError::Conflict)
    ));
    assert!(!destination.exists());
    assert!(
        DocumentFile::rename(&source, &destination, Vec::new())
            .unwrap()
            .is_empty()
    );
    assert_eq!(fs::read_to_string(&destination).unwrap(), "revised");
    assert!(!source.exists());

    let alias = directory.join("alias.rs");
    fs::hard_link(&destination, &alias).unwrap();
    let file = DocumentFile::open(&destination, 64).unwrap();
    let identity = file
        .file_identity()
        .expect("the source has a file identity");
    let moved = DocumentFile::rename(&destination, &source, vec![file])
        .unwrap()
        .remove(0);
    assert_eq!(moved.path(), source);
    assert_eq!(moved.file_identity(), Some(identity));
    assert_eq!(
        DocumentFile::open(&source, 64).unwrap().file_identity(),
        Some(identity)
    );
    assert_eq!(fs::read_to_string(&alias).unwrap(), "revised");
    assert!(!destination.exists());
}
