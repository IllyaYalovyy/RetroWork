//! What the user reviewed on each branch. It is kept outside the repository
//! and never committed.
//!
//! A repository has a folder that all its worktrees share, a branch has a
//! folder in it, and a file there keeps the marks of one reviewed file.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File},
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use retrowork_platform::{
    StateStore,
    changes::{Reviewed, Staged, without_older},
};
use serde::{Deserialize, Serialize};

use super::review::Text;
use crate::configurations::digest;

const SCHEMA: u32 = 1;
/// The mark with this id is of no file. It keeps what the branch was compared
/// with last.
const BASE: &str = "base";
/// The largest file that is read. It has two texts of a review.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// What the user reviewed in a file: the file without the changes that they
/// marked, and with them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Mark {
    pub(super) old: Text,
    pub(super) new: Text,
    /// What they saw that no lines show, such as another name of the file. A
    /// comparison says what there is of it.
    pub(super) facts: BTreeSet<String>,
}

impl Mark {
    /// `base` with those of its changes to `working` that are marked, and how
    /// many of them are. What is left between the result and `working` is to
    /// be reviewed.
    pub(super) fn apply(&self, base: &Text, working: &Text) -> (Text, Staged) {
        if self.old == *base && self.new == *working {
            return (working.clone(), Staged::Yes);
        }
        // A file that came or went since then is another change.
        let (Some(new), Some(now)) = (&self.new, working) else {
            return (base.clone(), Staged::No);
        };
        let old = self.old.as_deref().unwrap_or_default();
        let before = base.as_deref().unwrap_or_default();
        let kept = Reviewed { old, new }.apply(before, now);
        if kept == before {
            (base.clone(), Staged::No)
        } else if kept == **now {
            (working.clone(), Staged::Yes)
        } else {
            (Some(kept.into()), Staged::Partly)
        }
    }

    /// The mark once `new` is `base` with those of its changes to `working` that
    /// are marked. Marks that only show in another comparison stay, unless equal
    /// lines leave open which ones they are.
    pub(super) fn next(&self, base: &Text, working: &Text, new: Text) -> Self {
        let old = match (&self.new, base) {
            (Some(seen), Some(base)) => {
                let old = self.old.as_deref().unwrap_or_default();
                let without = without_older(old, seen, base);
                (!without.is_empty() || self.old.is_some()).then(|| without.into())
            }
            _ => base.clone(),
        };
        let facts = self.facts.clone();
        let mut next = Self { old, new, facts };
        if next.apply(base, working).0 != next.new {
            next.old.clone_from(base);
        }
        next
    }
}

/// A branch whose files the user reviews.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Branch {
    /// The folder of Git that all worktrees of the repository share.
    repository: PathBuf,
    /// The full name of the branch. A worktree without a branch has its own.
    name: String,
}

/// Names the marks of a worktree that is on no branch.
fn detached(worktree: &str) -> String {
    format!("HEAD@{worktree}")
}

impl Branch {
    /// The branch that the worktree of `repo` is on. While a branch is being
    /// rebased, the worktree still counts as being on it.
    pub(super) fn of(repo: &gix::Repository) -> gix::Result<Self> {
        let git = repo.git_dir();
        let rebased = || {
            ["rebase-merge", "rebase-apply"].iter().find_map(|state| {
                let name = fs::read_to_string(git.join(state).join("head-name")).ok()?;
                let name = name.trim_end();
                name.starts_with("refs/heads/").then(|| name.to_owned())
            })
        };
        let common = repo.common_dir();
        let common = common.canonicalize().unwrap_or_else(|_| common.to_owned());
        let worktree = || match git.file_name() {
            Some(worktree)
                if git
                    .parent()
                    .is_some_and(|parent| parent.ends_with("worktrees")) =>
            {
                worktree.to_string_lossy().into_owned()
            }
            _ => String::new(),
        };
        let name = repo.head_name()?.map(|name| name.as_bstr().to_string());
        Ok(Self {
            repository: common,
            name: (name.or_else(rebased)).unwrap_or_else(|| detached(&worktree())),
        })
    }

    /// The name of its folder.
    fn folder(&self) -> PathBuf {
        Path::new(&digest(&self.repository)).join(digest(Path::new(&self.name)))
    }
}

/// The marks of a file as they are on disk.
#[derive(Serialize, Deserialize)]
struct Stored {
    schema: u32,
    /// The id of the reviewed file.
    file: String,
    old: Option<String>,
    new: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    facts: BTreeSet<String>,
}

/// The marks of the branches that were reviewed since the start. The user
/// interface sets them. A worker reads and writes the files.
#[derive(Default)]
pub(super) struct Marks {
    /// The folder that keeps them. Without it they are lost at the end.
    folder: Option<PathBuf>,
    known: Mutex<Known>,
    /// Held while files are written.
    writing: Mutex<()>,
}

#[derive(Default)]
struct Known {
    /// The marks of each file by its id.
    branches: BTreeMap<Branch, BTreeMap<String, Arc<Mark>>>,
    /// The files whose marks changed since they were written.
    unsaved: BTreeSet<(Branch, String)>,
}

impl Marks {
    pub(super) fn new(folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            ..Self::default()
        }
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().expect("review marks")
    }

    /// The marks in the file with this id.
    pub(super) fn of(&self, branch: &Branch, file: &str) -> Option<Arc<Mark>> {
        self.known().branches.get(branch)?.get(file).cloned()
    }

    /// Replaces the marks in the file with this id. [`save`](Self::save)
    /// writes them.
    pub(super) fn set(&self, branch: &Branch, file: &str, mark: Option<Mark>) {
        let mut known = self.known();
        let marks = known.branches.entry(branch.clone()).or_default();
        match mark {
            Some(mark) => drop(marks.insert(file.to_owned(), Arc::new(mark))),
            None => drop(marks.remove(file)),
        }
        known.unsaved.insert((branch.clone(), file.to_owned()));
    }

    /// The name of what the files of `branch` were compared with last.
    pub(super) fn base(&self, branch: &Branch) -> Text {
        self.of(branch, BASE)?.old.clone()
    }

    /// Remembers what the files of `branch` are compared with.
    /// [`save`](Self::save) writes that.
    pub(super) fn set_base(&self, branch: &Branch, base: String) {
        let mark = Mark {
            old: Some(base.into()),
            ..Mark::default()
        };
        self.set(branch, BASE, Some(mark));
    }

    /// Reads the marks of `branch` unless they are known, and removes those of
    /// branches that are gone. What cannot be read is to be reviewed again.
    pub(super) fn load(&self, repo: &gix::Repository, branch: &Branch) {
        let Some(folder) = &self.folder else { return };
        if self.known().branches.contains_key(branch) {
            return;
        }
        let folder = folder.join(branch.folder());
        let read = (fs::read_dir(&folder).into_iter().flatten())
            .filter_map(|file| read(&file.ok()?.path()))
            .collect();
        (self.known().branches)
            .entry(branch.clone())
            .or_insert(read);
        if let Some(repository) = folder.parent() {
            let _ = remove_gone(repository, repo, branch);
        }
    }

    /// Writes the marks that changed, after another thread that writes some is
    /// done. The rest is written too when one file cannot be.
    pub(super) fn save(&self) -> io::Result<()> {
        let _writing = self.writing.lock().expect("review marks");
        let (unsaved, folder) = match &self.folder {
            Some(folder) => (std::mem::take(&mut self.known().unsaved), folder),
            None => return Ok(()),
        };
        let mut result = Ok(());
        for (branch, file) in unsaved {
            let name = format!("{}.json", digest(Path::new(&file)));
            let path = folder.join(branch.folder()).join(name);
            let written = match self.of(&branch, &file) {
                Some(mark) => write(path, file, &mark),
                None => match fs::remove_file(path) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                    _ => Ok(()),
                },
            };
            result = result.and(written);
        }
        result
    }
}

fn read(path: &Path) -> Option<(String, Arc<Mark>)> {
    let mut text = String::new();
    let file = File::open(path).ok()?;
    file.take(MAX_FILE_BYTES).read_to_string(&mut text).ok()?;
    let stored: Stored = serde_json::from_str(&text).ok()?;
    let mark = Mark {
        old: stored.old.map(Arc::from),
        new: stored.new.map(Arc::from),
        facts: stored.facts,
    };
    (stored.schema == SCHEMA).then(|| (stored.file, Arc::new(mark)))
}

fn write(path: PathBuf, file: String, mark: &Mark) -> io::Result<()> {
    let text = |text: &Text| text.as_deref().map(str::to_owned);
    let stored = Stored {
        schema: SCHEMA,
        file,
        old: text(&mark.old),
        new: text(&mark.new),
        facts: mark.facts.clone(),
    };
    StateStore::new(retrowork_platform::here().files(), path)
        .save(&stored)
        .map(drop)
}

/// Removes the marks of the branches and worktrees of `repo` that do not exist
/// any more from the `folder` of the repository.
fn remove_gone(
    folder: &Path,
    repo: &gix::Repository,
    current: &Branch,
) -> Result<(), Box<dyn Error>> {
    let mut names = vec![current.name.clone(), detached("")];
    for branch in repo.references()?.local_branches()? {
        names.push(
            branch
                .map_err(|error| error.to_string())?
                .name()
                .as_bstr()
                .to_string(),
        );
    }
    for worktree in repo.worktrees()? {
        names.push(detached(&worktree.id()?.to_string()));
    }
    let names: BTreeSet<_> = (names.iter()).map(|name| digest(Path::new(name))).collect();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if !names.contains(&*entry.file_name().to_string_lossy()) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::repository::tests::{git, init};

    fn text(text: &str) -> Text {
        Some(text.into())
    }

    #[test]
    fn marks_of_a_branch_outlast_the_session_but_not_the_branch() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repo");
        fs::create_dir(&root).unwrap();
        init(&root);
        git(&root, &["commit", "--allow-empty", "-m", "Base"]);
        git(&root, &["switch", "-c", "topic/one"]);
        let folder = directory.path().join("state");
        let marks = || Marks::new(Some(folder.clone()));
        let repo = gix::open(&root).unwrap();
        let topic = Branch::of(&repo).unwrap();

        let mark = Mark {
            old: text("a\n"),
            new: None,
            facts: ["it has another name".into()].into(),
        };
        let first = marks();
        first.load(&repo, &topic);
        first.set(&topic, "file:gone.rs", Some(mark.clone()));
        first.set(&topic, "file:kept.rs", Some(mark.clone()));
        first.set(&topic, "file:kept.rs", None);
        first.set_base(&topic, "branch:refs/heads/main".into());
        first.save().unwrap();
        let second = marks();
        second.load(&repo, &topic);
        assert_eq!(second.of(&topic, "file:gone.rs").as_deref(), Some(&mark));
        assert_eq!(second.of(&topic, "file:kept.rs"), None);
        assert_eq!(second.base(&topic), text("branch:refs/heads/main"));

        // Another worktree of the repository can have the branch, also while
        // Git moves its commits.
        git(&root, &["switch", "--detach"]);
        let other = directory.path().join("other");
        git(
            &root,
            &["worktree", "add", other.to_str().unwrap(), "topic/one"],
        );
        let repo = gix::open(&other).unwrap();
        assert_eq!(Branch::of(&repo).unwrap(), topic);
        git(&other, &["switch", "--detach"]);
        let alone = Branch::of(&repo).unwrap();
        assert_ne!(alone, topic);
        assert_ne!(alone, Branch::of(&gix::open(&root).unwrap()).unwrap());
        fs::create_dir(repo.git_dir().join("rebase-merge")).unwrap();
        let name = repo.git_dir().join("rebase-merge/head-name");
        fs::write(name, "refs/heads/topic/one\n").unwrap();
        assert_eq!(Branch::of(&repo).unwrap(), topic);

        // The marks go with the branch, once another one is reviewed.
        git(&root, &["update-ref", "-d", "refs/heads/topic/one"]);
        let root = gix::open(&root).unwrap();
        marks().load(&root, &Branch::of(&root).unwrap());
        assert!(!folder.join(topic.folder()).exists());
    }

    #[test]
    fn a_tick_counts_where_it_was_made() {
        let lines = |words: &str| text(&words.replace(' ', "\n"));
        // The equal lines do not tell which of them went in another comparison.
        let base = lines("same b c d");
        let mark = Mark {
            old: lines("1 2 3 4 same b c same 5 d"),
            new: base.clone(),
            ..Mark::default()
        };
        let working = lines("same same e same f b c d");
        let seen = lines("same same b c d");
        let next = mark.next(&base, &working, seen.clone());
        assert_eq!(next.apply(&base, &working), (seen, Staged::Partly));
        // A file is gone in which changes were reviewed before.
        let next = mark.next(&lines("1 same b c d"), &None, None);
        assert_eq!(next.apply(&lines("1 same b c d"), &None).1, Staged::Yes);
    }

    #[test]
    fn a_file_that_comes_or_goes_is_reviewed_as_a_whole() {
        let gone = Mark {
            old: text("a\n"),
            ..Mark::default()
        };
        assert_eq!(gone.apply(&text("a\n"), &None), (None, Staged::Yes));
        assert_eq!(gone.apply(&text("b\n"), &None), (text("b\n"), Staged::No));
        assert_eq!(gone.apply(&text("a\n"), &text("")).1, Staged::No);

        let new = Mark::default().next(&None, &text("a\nb\n"), text("a\nb\n"));
        assert_eq!(new.old, None);
        assert_eq!(new.apply(&None, &text("a\nb\n")).1, Staged::Yes);
        assert_eq!(
            new.apply(&None, &text("a\nb\nc\n")),
            (text("a\nb\n"), Staged::Partly)
        );
        assert_eq!(new.apply(&None, &None), (None, Staged::No));
    }
}
