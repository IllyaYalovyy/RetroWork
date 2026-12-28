//! Goes through folders on the disk and in memory.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use fastrand::Rng;
use ignore::WalkBuilder;
use retrowork_host::files::{
    Disk, Files, Memory,
    walk::{Found, Rules, Walk, is_left_out},
};

fn disk() -> Files {
    Arc::new(Disk)
}

/// The paths below `root` that a walk comes to.
fn below(root: &Path, walk: Walk<'_>) -> Vec<String> {
    let path = |found: Found| found.path.strip_prefix(root).unwrap().display().to_string();
    walk.map(|found| path(found.unwrap())).collect()
}

/// Files in memory, with their texts.
fn memory(texts: &[(&str, &str)]) -> Files {
    let files: Files = Arc::new(Memory::new());
    for (path, text) in texts {
        let path = Path::new(path);
        files.create_dir_all(path.parent().unwrap()).unwrap();
        files.write(path, text.as_bytes()).unwrap();
    }
    files
}

#[test]
fn a_folder_comes_before_what_is_in_it_and_names_in_their_order() {
    let files = memory(&[
        ("/project/b/two.rs", ""),
        ("/project/b/one.rs", ""),
        ("/project/b.rs", ""),
        ("/project/a.rs", ""),
    ]);
    let root = Path::new("/project");
    assert_eq!(
        below(root, Walk::new(&files, root)),
        ["", "a.rs", "b", "b/one.rs", "b/two.rs", "b.rs"]
    );
    assert_eq!(
        below(root, Walk::new(&files, root).max_depth(1)),
        ["", "a.rs", "b", "b.rs"]
    );
    assert_eq!(below(root, Walk::new(&files, root).max_depth(0)), [""]);
}

#[test]
fn a_file_added_to_a_folder_that_was_told_is_found() {
    let files = memory(&[("/project/folder/one.rs", "")]);
    let root = Path::new("/project");
    let mut walk = Walk::new(&files, root);
    let mut next = || walk.next().unwrap().unwrap().path;
    assert_eq!(next(), root);
    assert_eq!(next(), root.join("folder"));
    let added = root.join("folder/added.rs");
    files.write(&added, b"").unwrap();
    assert_eq!(next(), added);
}

#[test]
fn what_is_not_wanted_is_left_out_with_all_below_it() {
    let files = memory(&[
        ("/project/target/debug/x.rs", ""),
        ("/project/.hidden/x.rs", ""),
        ("/project/.shown/x.rs", ""),
        ("/project/.gitignore", "!.shown\n"),
        ("/project/src/x.rs", ""),
    ]);
    let root = Path::new("/project");
    let walk = Walk::new(&files, root).only(|found| found.name() != "target");
    assert_eq!(
        below(root, walk.without_dots()),
        ["", ".shown", ".shown/x.rs", "src", "src/x.rs"]
    );
}

#[test]
fn rules_above_the_start_count_also_when_it_is_reached_through_a_link() {
    let files = memory(&[
        ("/project/.gitignore", "/part/left.rs\n"),
        ("/project/part/left.rs", ""),
        ("/project/part/kept.rs", ""),
    ]);
    let link = Path::new("/link");
    files.symlink(Path::new("/project/part"), link).unwrap();
    for start in [link, Path::new("/project/part")] {
        assert_eq!(below(start, Walk::new(&files, start)), ["", "kept.rs"]);
    }
}

#[test]
fn a_worktree_has_the_rules_that_its_repository_does_not_share() {
    let root = Path::new("/two");
    for repository in ["/one/.git", "../one/.git"] {
        let files = memory(&[
            ("/one/.git/info/exclude", "secret\n"),
            ("/one/.git/worktrees/two/commondir", "../..\n"),
            (
                "/two/.git",
                &format!("gitdir: {repository}/worktrees/two\n"),
            ),
            ("/two/secret", ""),
            ("/two/shown", ""),
        ]);
        let found = below(root, Walk::new(&files, root).without_dots());
        assert_eq!(found, ["", "shown"], "{repository}");
        assert!(is_left_out(&files, root, &root.join("secret"), false));
    }
}

#[test]
fn a_missing_start_and_a_folder_without_access_are_told() {
    let folder = tempfile::tempdir().unwrap();
    let files = disk();
    let missing = folder.path().join("missing");
    let told: Vec<_> = Walk::new(&files, &missing).collect();
    assert!(matches!(&told[..], [Err(unread)] if unread.path == missing));

    let closed = folder.path().join("closed");
    fs::create_dir(&closed).unwrap();
    fs::write(folder.path().join("file"), "").unwrap();
    files.set_mode(&closed, 0o000).unwrap();
    let told: Vec<_> = Walk::new(&files, folder.path()).collect();
    files.set_mode(&closed, 0o755).unwrap();
    // Root can read everything.
    if files.user() != 0 {
        assert!(matches!(&told[..], [Ok(_), Ok(_), Err(unread), Ok(_)] if unread.path == closed));
    }
}

#[test]
fn links_are_told_but_not_followed() {
    let files = memory(&[("/other/x.rs", ""), ("/project/a.rs", "")]);
    let root = Path::new("/project");
    files
        .symlink(Path::new("/other"), &root.join("link"))
        .unwrap();
    let found: Vec<_> = Walk::new(&files, root).flatten().collect();
    assert_eq!(found.len(), 3);
    assert!(!found[2].is_file() && !found[2].is_folder());
}

#[test]
fn a_file_with_rules_may_have_lines_that_are_none() {
    let files = memory(&[
        (
            "/project/.gitignore",
            "\u{feff}first.rs\r\n[\r\n# note\r\nlast.rs",
        ),
        ("/project/first.rs", ""),
        ("/project/last.rs", ""),
        ("/project/kept.rs", ""),
    ]);
    let rules = Rules::of(&files, Path::new("/project"));
    let hides = |name: &str| rules.hide(&Path::new("/project").join(name), false);
    assert!(hides("first.rs") && hides("last.rs") && !hides("kept.rs"));
}

/// A project with rules here and there. The same number makes the same one.
fn project(root: &Path, number: u64) {
    const NAMES: [&str; 8] = ["a", "b", "ab", ".c", "x.rs", "y.rs", "z.o", "target"];
    const RULES: [&str; 22] = [
        "a",
        "/a",
        "a/",
        "*.rs",
        "!x.rs",
        "b/*",
        "**/b",
        "!b/",
        "ab/x.rs",
        "\\!a",
        "#a",
        "b ",
        "/b/**",
        "!/a",
        "[ab]",
        "a/**/x.rs",
        ".c",
        "!.c",
        "target",
        "*",
        "!*/",
        "x.rs/",
    ];
    let mut random = Rng::with_seed(number);
    let lines = |random: &mut Rng| -> String {
        let count = random.usize(1..4);
        (0..count)
            .map(|_| format!("{}\n", random.choice(RULES).unwrap()))
            .collect()
    };
    let mut folders = vec![(root.to_owned(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        fs::create_dir_all(&folder).unwrap();
        for name in [".gitignore", ".ignore"] {
            if random.usize(0..4) == 0 {
                fs::write(folder.join(name), lines(&mut random)).unwrap();
            }
        }
        match random.usize(0..10) {
            0 => {
                fs::create_dir_all(folder.join(".git/info")).unwrap();
                fs::write(folder.join(".git/info/exclude"), lines(&mut random)).unwrap();
            }
            1 => {
                let git = root.with_extension(format!("git-{}", random.u32(..)));
                let own = git.join("worktrees/one");
                fs::create_dir_all(&own).unwrap();
                fs::create_dir_all(git.join("info")).unwrap();
                fs::write(own.join("commondir"), "../..\n").unwrap();
                fs::write(git.join("info/exclude"), lines(&mut random)).unwrap();
                fs::write(folder.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
            }
            _ => {}
        }
        for name in NAMES {
            match random.usize(0..5) {
                0 | 1 if depth < 3 => folders.push((folder.join(name), depth + 1)),
                2 | 3 => fs::write(folder.join(name), "").unwrap(),
                _ => {}
            }
        }
    }
}

#[test]
fn the_same_files_are_left_out_as_by_other_tools() {
    let files = disk();
    for number in 0..40 {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap().join("project");
        project(&root, number);
        let folders: Vec<PathBuf> = (Walk::new(&files, &root).max_depth(1))
            .filter_map(|found| found.ok().filter(Found::is_folder))
            .map(|found| found.path)
            .collect();
        for start in &folders {
            for with_dots in [true, false] {
                let expected: BTreeSet<_> = WalkBuilder::new(start)
                    .hidden(!with_dots)
                    .require_git(false)
                    .git_global(false)
                    .build()
                    .map(|found| found.unwrap().into_path())
                    .collect();
                let walk = Walk::new(&files, start);
                let walk = if with_dots { walk } else { walk.without_dots() };
                let found: Vec<_> = walk.map(|found| found.unwrap().path).collect();
                assert!(found.is_sorted(), "{found:?}");
                let found: BTreeSet<_> = found.into_iter().collect();
                assert_eq!(found, expected, "project {number} from {}", start.display());
            }
        }
        // One path by itself is judged as on a walk.
        let walked: BTreeSet<_> = (Walk::new(&files, &root))
            .map(|found| found.unwrap().path)
            .collect();
        for entry in walkdir(&root) {
            let is_folder = entry.is_dir();
            let is_left_out = is_left_out(&files, &root, &entry, is_folder);
            assert_eq!(is_left_out, !walked.contains(&entry), "{}", entry.display());
        }
    }
}

/// Everything below a folder.
fn walkdir(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walkdir(&path));
        }
        found.push(path);
    }
    found
}
