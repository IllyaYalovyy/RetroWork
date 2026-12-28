//! Where threads are kept: a folder for each repository, with a file for each
//! thread.
//!
//! The folder is outside the repository, so comments are never committed. All
//! worktrees and branches of a repository share it. With a file for each
//! thread, a damaged file costs only one thread, and other programs can add
//! threads and replies.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

use retrowork_host::files::Files;
use retrowork_platform::StateStore;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::thread::{Change, SCHEMA, Thread, ThreadId};

/// The largest thread file that is read.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

const ENDING: &str = "json";

/// Where the comments on some files belong.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Home {
    /// The folder that the paths in the threads start from.
    #[serde(with = "retrowork_host::raw_path")]
    pub(crate) root: PathBuf,
    /// The name of the folder that keeps the threads. Worktrees of one
    /// repository have different roots and the same name.
    pub(crate) name: String,
    /// Whether the root is a repository or a project, or else just the folder of
    /// a file that was opened by itself.
    is_project: bool,
}

impl Home {
    /// The home of files in `directory`: the Git worktree around it. Without
    /// one it is the innermost of the open `projects` around the directory,
    /// or else the directory itself. A project that becomes a repository
    /// later keeps its name.
    pub(crate) fn find(files: &Files, directory: &Path, projects: &[PathBuf]) -> Self {
        let project = || {
            let root = (projects.iter())
                .filter_map(|project| files.canonicalize(project).ok())
                .filter(|project| directory.starts_with(project))
                .max_by_key(|project| project.as_os_str().len())?;
            Some((root.clone(), root))
        };
        let found = worktree(files, directory).or_else(project);
        let is_project = found.is_some();
        let (root, repository) =
            found.unwrap_or_else(|| (directory.to_owned(), directory.to_owned()));
        Self {
            name: folder_name(&repository),
            root,
            is_project,
        }
    }

    /// The part of a path that tells whether the file is hidden: what comes after
    /// the folder of the project, or all of it outside of projects.
    pub(crate) fn visible_path(&self, path: &str) -> PathBuf {
        if self.is_project {
            path.into()
        } else {
            self.root.join(path)
        }
    }
}

/// The worktree around `directory`, and the folder that stands for its
/// repository: the main worktree, or the repository itself when it has none.
fn worktree(files: &Files, directory: &Path) -> Option<(PathBuf, PathBuf)> {
    let (repository, _) = gix_discover::upwards(directory).ok()?;
    let (git, worktree) = repository.into_repository_and_work_tree_directories();
    let root = files.canonicalize(&worktree?).ok()?;
    // A linked worktree names the directory it shares with the others.
    let shared = match gix_discover::path::from_plain_file(&git.join("commondir")) {
        Some(Ok(shared)) => git.join(shared),
        _ => git,
    };
    let shared = files.canonicalize(&shared).ok()?;
    let repository = match shared.parent() {
        Some(parent) if shared.file_name() == Some(OsStr::new(gix_discover::DOT_GIT_DIR)) => {
            parent.to_owned()
        }
        _ => shared,
    };
    Some((root, repository))
}

/// A name that people recognize, with a digest of the path that keeps
/// repositories of the same name apart.
fn folder_name(repository: &Path) -> String {
    let digest = sha2::Sha256::digest(repository.as_os_str().as_encoded_bytes());
    let digest: String = (digest.iter().take(8))
        .map(|byte| format!("{byte:02x}"))
        .collect();
    match repository.file_name() {
        Some(name) => format!("{}-{digest}", name.to_string_lossy()),
        None => digest,
    }
}

/// The threads in `folder`, and what is wrong with files that cannot be used.
pub(crate) fn read_all(files: &Files, folder: &Path) -> (BTreeMap<ThreadId, Thread>, Vec<String>) {
    let (mut threads, mut problems) = (BTreeMap::new(), Vec::new());
    let entries = match files.read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return (threads, problems),
        Err(error) => {
            problems.push(format!("Cannot read {}: {error}", folder.display()));
            return (threads, problems);
        }
    };
    for path in entries.filter_map(|entry| Some(folder.join(entry.ok()?.name))) {
        let Some(name) = thread_name(&path) else {
            continue;
        };
        match read(files, &path) {
            Ok(Some(thread)) => {
                threads.insert(name, thread);
            }
            Ok(None) => {}
            Err(problem) => problems.push(problem),
        }
    }
    problems.sort();
    (threads, problems)
}

/// The thread that the file at `path` keeps, by its name.
fn thread_name(path: &Path) -> Option<ThreadId> {
    (path.extension() == Some(OsStr::new(ENDING)))
        .then(|| path.file_stem()?.to_str())
        .flatten()
        .map(ThreadId::named)
}

fn thread_file(folder: &Path, thread: &ThreadId) -> PathBuf {
    folder.join(format!("{thread}.{ENDING}"))
}

/// Reads one thread. A file that does not exist is none.
fn read(files: &Files, path: &Path) -> Result<Option<Thread>, String> {
    let problem = |reason: String| format!("Cannot use {}: {reason}", path.display());
    let bytes = match files.read_up_to(path, MAX_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(problem(error.to_string())),
    };
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| problem(error.to_string()))?;
    match value["schema"].as_u64() {
        Some(schema) if schema > u64::from(SCHEMA) => {
            Err(problem("it was written by a newer version".into()))
        }
        _ => (serde_json::from_value(value).map(Some)).map_err(|error| problem(error.to_string())),
    }
}

/// Makes `change` to the file of `thread`, as it is on disk now. A thread that
/// has no file gets one that holds `after`, but only for a change with text:
/// one that was deleted elsewhere does not come back just because its lines
/// moved. The file of a thread without entries is deleted.
pub(crate) fn write(
    files: &Files,
    folder: &Path,
    thread: &ThreadId,
    change: &Change,
    after: &Thread,
) -> Result<(), String> {
    let path = thread_file(folder, thread);
    let thread = match read(files, &path)? {
        Some(mut thread) => {
            change.apply(&mut thread);
            thread
        }
        None if change.has_text() => after.clone(),
        None => return Ok(()),
    };
    let written = if thread.entries.is_empty() {
        files.remove_file(&path)
    } else {
        StateStore::new(files, path.clone())
            .save(&thread)
            .map(|_| ())
    };
    written.map_err(|error| format!("Cannot save the comment in {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        anchor::Source,
        thread::{Author, Entry},
    };
    use retrowork_host::files::{Disk, Memory};
    use std::{fs, process::Command, sync::Arc};

    fn git(directory: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "user.name=RetroWork"])
            .args(["-c", "user.email=test@example.invalid"])
            .args(args)
            .current_dir(directory)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn disk() -> Files {
        Arc::new(Disk)
    }

    /// Files in memory and the folder of a home there.
    fn memory() -> (Files, &'static Path) {
        (Arc::new(Memory::new()), Path::new("/comments/app"))
    }

    /// An empty directory, by the path that has no links in it.
    fn directory() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap();
        (directory, path)
    }

    fn thread() -> Thread {
        Thread::new("a.rs".into(), Source::new("one\ntwo\n").anchor(1..2))
    }

    fn say(text: &str) -> Change {
        Change::Say(Entry {
            author: Author::User,
            written: "2026-01-02T03:04:05Z".parse().unwrap(),
            edited: None,
            text: text.into(),
        })
    }

    /// Makes `change` to `thread` and to its file, as the module does.
    fn make(files: &Files, folder: &Path, id: &ThreadId, thread: &mut Thread, change: &Change) {
        change.apply(thread);
        write(files, folder, id, change, thread).unwrap();
    }

    fn texts(thread: &Thread) -> Vec<&str> {
        (thread.entries.iter())
            .map(|entry| entry.text.as_str())
            .collect()
    }

    #[test]
    fn all_worktrees_of_a_repository_share_a_home() {
        let (_directory, root) = directory();
        let (main, other) = (root.join("main"), root.join("other"));
        fs::create_dir_all(main.join("src")).unwrap();
        git(&main, &["init"]);
        git(&main, &["commit", "--allow-empty", "-m", "Base"]);
        git(&main, &["worktree", "add", "../other"]);
        let home = Home::find(&disk(), &main.join("src"), &[]);
        assert_eq!(home.root, main);
        assert!(home.name.starts_with("main-"), "{}", home.name);
        let linked = Home::find(&disk(), &other, &[]);
        assert_eq!((linked.root, linked.name), (other, home.name));
    }

    #[test]
    fn files_outside_a_repository_belong_to_their_project() {
        let (_directory, root) = directory();
        let (project, inner) = (root.join("project"), root.join("project/inner"));
        fs::create_dir_all(inner.join("src")).unwrap();
        let projects = [root.join("gone"), project.clone(), inner.clone()];
        let home = Home::find(&disk(), &inner.join("src"), &projects);
        assert_eq!(home.root, inner);
        let home = Home::find(&disk(), &project, &projects);
        assert_eq!(home.root, project);
        assert_eq!(home.visible_path("a.rs"), Path::new("a.rs"));
        let folder = Home::find(&disk(), &root, &projects);
        assert_eq!(folder.root, root);
        assert_eq!(folder.visible_path("a.rs"), root.join("a.rs"));
        // Its comments stay when the project becomes a repository.
        git(&project, &["init"]);
        assert_eq!(Home::find(&disk(), &project, &[]), home);
    }

    #[test]
    fn a_change_keeps_what_others_wrote_meanwhile() {
        let (files, folder) = memory();
        let id = ThreadId::unique();
        let (mut here, mut elsewhere) = (thread(), thread());
        make(&files, folder, &id, &mut here, &say("Mine"));
        write(&files, folder, &id, &say("Theirs"), &elsewhere).unwrap();
        make(&files, folder, &id, &mut here, &Change::Resolve(true));
        let (threads, problems) = read_all(&files, folder);
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(texts(&threads[&id]), ["Mine", "Theirs"]);
        assert!(threads[&id].resolved);

        // A thread that was deleted elsewhere returns only for a new remark.
        files.remove_file(&thread_file(folder, &id)).unwrap();
        make(&files, folder, &id, &mut here, &Change::Resolve(false));
        assert!(read_all(&files, folder).0.is_empty());
        make(&files, folder, &id, &mut elsewhere, &say("Still open"));
        assert_eq!(texts(&read_all(&files, folder).0[&id]), ["Still open"]);
    }

    #[test]
    fn the_file_goes_with_the_last_remark() {
        let (files, folder) = memory();
        let (id, mut thread) = (ThreadId::unique(), thread());
        make(&files, folder, &id, &mut thread, &say("Only one"));
        let written = thread.entries[0].written;
        make(&files, folder, &id, &mut thread, &Change::Remove(written));
        assert_eq!(files.read_dir(folder).unwrap().count(), 0);
    }

    #[test]
    fn files_that_cannot_be_used_are_named_and_left_alone() {
        let (files, folder) = memory();
        let mut good = thread();
        make(
            &files,
            folder,
            &ThreadId::named("good"),
            &mut good,
            &say("Fine"),
        );
        let newer = r#"{"schema": 99, "said": []}"#;
        let keep =
            |name: &str, text: &str| files.write(&folder.join(name), text.as_bytes()).unwrap();
        keep("newer.json", newer);
        keep("torn.json", "{\"schema\": 1, \"pa");
        keep("notes.txt", "not a thread");
        let (threads, problems) = read_all(&files, folder);
        assert_eq!(threads.len(), 1);
        let [first, second] = problems.as_slice() else {
            panic!("{problems:?}");
        };
        assert!(
            first.contains("newer.json") && first.contains("newer version"),
            "{first}"
        );
        assert!(second.contains("torn.json"), "{second}");
        let id = ThreadId::named("newer");
        assert!(write(&files, folder, &id, &say("Lost?"), &good).is_err());
        let text = files.read_to_string(&folder.join("newer.json")).unwrap();
        assert_eq!(text, newer);
        assert_eq!(
            read_all(&files, &folder.join("nowhere")),
            Default::default()
        );
    }
}
