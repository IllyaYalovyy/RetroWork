//! What the user reviewed on each branch. It is kept on their own computer, outside
//! the repository, and never committed.
//!
//! A repository has a folder that all its worktrees share, a branch has a
//! folder in it, and a file there keeps the marks of one reviewed file.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    error::Error,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    work::{Link, Lost, Question, Told, Work},
};
use retrowork_platform::{
    StateStore,
    changes::{Reviewed, Staged, without_older},
    host::Running,
    review::ReviewFile,
};
use serde::{Deserialize, Serialize};

use super::review::Text;
use crate::{configurations::digest, navigation};

const SCHEMA: u32 = 1;
/// The mark with this id is of no file. It keeps what the branch was compared
/// with last.
const BASE: &str = "base";
/// The largest file that is read. It has two texts of a review.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// The most that is read of a file in which Git notes a name.
const MAX_NAME_BYTES: u64 = 64 * 1024;

/// What the user reviewed in a file: the file without the changes that they
/// marked, and with them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Mark {
    #[serde(with = "retrowork_host::once")]
    pub(super) old: Text,
    #[serde(with = "retrowork_host::once")]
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
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct Branch {
    /// The folder of Git that all worktrees of the repository share.
    repository: RawPath,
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
    pub(super) fn of(files: &Files, repo: &gix::Repository) -> gix::Result<Self> {
        let git = repo.git_dir();
        let rebased = || {
            ["rebase-merge", "rebase-apply"].iter().find_map(|state| {
                let name = git.join(state).join("head-name");
                let name = files.read_to_string_up_to(&name, MAX_NAME_BYTES).ok()?;
                let name = name.trim_end();
                name.starts_with("refs/heads/").then(|| name.to_owned())
            })
        };
        let common = repo.common_dir();
        let common = (files.canonicalize(common)).unwrap_or_else(|_| common.to_owned());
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
            repository: common.into(),
            name: (name.or_else(rebased)).unwrap_or_else(|| detached(&worktree())),
        })
    }

    /// The name of its folder.
    fn folder(&self) -> PathBuf {
        Path::new(&digest(&self.repository)).join(digest(Path::new(&self.name)))
    }
}

/// Finds the names of all branches that a repository can have marks for, from the root
/// of one of its worktrees. There is no answer if some cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FindBranches(pub(super) PathBuf);

impl FindBranches {
    fn names(&self, files: &Files) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let repo = gix::open(&self.0)?;
        let mut names = BTreeSet::from([Branch::of(files, &repo)?.name, detached("")]);
        for branch in repo.references()?.local_branches()? {
            let branch = branch.map_err(|error| error.to_string())?;
            names.insert(branch.name().as_bstr().to_string());
        }
        for worktree in repo.worktrees()? {
            names.insert(detached(&worktree.id()?.to_string()));
        }
        Ok(names)
    }
}

impl Question for FindBranches {
    const NAME: &'static str = "find the branches of a repository";
    type Answer = Option<BTreeSet<String>>;

    fn answer(self, place: &Place) -> Self::Answer {
        self.names(place.files()).ok()
    }

    fn lost(_: Lost) -> Self::Answer {
        None
    }
}

/// The marks in the files of a branch, by the ids of the files.
type InFiles = BTreeMap<String, Arc<Mark>>;

/// The marks of the branches that were reviewed since the start. They are read from
/// disk when they are first needed, and each change is written there.
#[derive(Default)]
pub(super) struct Marks {
    /// The marks of each branch, `None` while they are read.
    branches: RefCell<BTreeMap<Branch, Option<InFiles>>>,
    /// Without it the marks are lost at the end.
    keeper: RefCell<Option<Running<Keep>>>,
}

impl Marks {
    /// Lets the marks be read and written by `keeper`, a [`KeepMarks`].
    pub(super) fn keep(&self, keeper: Running<Keep>) {
        self.keeper.replace(Some(keeper));
    }

    /// Whether the marks of `branch` are known. If they are not, they are read, and
    /// [`take`](Self::take) learns them. Returns `None` if that begins now.
    pub(super) fn know(&self, branch: &Branch) -> Option<bool> {
        if let Some(marks) = self.branches.borrow().get(branch) {
            return Some(marks.is_some());
        }
        let is_read = self.send(Keep::Read(branch.clone()));
        let marks = (!is_read).then(InFiles::new);
        self.branches.borrow_mut().insert(branch.clone(), marks);
        (!is_read).then_some(true)
    }

    /// Takes the marks that were read of a branch.
    pub(super) fn take(&self, branch: Branch, marks: InFiles) {
        (self.branches.borrow_mut().entry(branch).or_default()).get_or_insert(marks);
    }

    /// Goes on without the marks that are still to be read, and writes no others.
    pub(super) fn give_up(&self) {
        self.keeper.replace(None);
        for marks in self.branches.borrow_mut().values_mut() {
            marks.get_or_insert_default();
        }
    }

    /// Removes the marks of all branches of the repository of `branch` that are not
    /// among `names`.
    pub(super) fn forget_others(&self, branch: &Branch, names: BTreeSet<String>) {
        self.send(Keep::Forget {
            repository: branch.repository.clone(),
            except: names,
        });
    }

    fn send(&self, keep: Keep) -> bool {
        (self.keeper.borrow().as_ref()).is_some_and(|keeper| keeper.send(keep))
    }

    /// The marks in the file with this id.
    fn of(&self, branch: &Branch, file: &str) -> Option<Arc<Mark>> {
        let branches = self.branches.borrow();
        branches.get(branch)?.as_ref()?.get(file).cloned()
    }

    /// The marks in `file`, which can be from before it was renamed.
    pub(super) fn in_file(&self, branch: &Branch, file: &ReviewFile) -> Option<Arc<Mark>> {
        let before = || {
            let old = Path::new(file.old_path.as_ref()?);
            self.of(branch, &navigation::file_id(old))
        };
        self.of(branch, &file.id).or_else(before)
    }

    /// Replaces the marks in the file with this id.
    pub(super) fn set(&self, branch: &Branch, file: &str, mark: Option<Mark>) {
        let mark = mark.map(Arc::new);
        {
            let mut branches = self.branches.borrow_mut();
            let marks = branches.entry(branch.clone()).or_default();
            let marks = marks.get_or_insert_default();
            match &mark {
                Some(mark) => drop(marks.insert(file.to_owned(), Arc::clone(mark))),
                None => drop(marks.remove(file)),
            }
        }
        self.send(Keep::Write {
            branch: branch.clone(),
            file: file.to_owned(),
            mark,
        });
    }

    /// The name of what the files of `branch` were compared with last.
    pub(super) fn base(&self, branch: &Branch) -> Text {
        self.of(branch, BASE)?.old.clone()
    }

    /// Remembers what the files of `branch` are compared with.
    pub(super) fn set_base(&self, branch: &Branch, base: String) {
        let mark = Mark {
            old: Some(base.into()),
            ..Mark::default()
        };
        self.set(branch, BASE, Some(mark));
    }
}

/// Keeps marks in a folder of the user's own computer until nobody sends requests any
/// more. The requests that were sent before are still done then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct KeepMarks(pub(super) PathBuf);

/// What is to be done with the marks on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Keep {
    /// Reads those of a branch.
    Read(Branch),
    /// Writes those in the file with this id, or removes them.
    Write {
        branch: Branch,
        file: String,
        mark: Option<Arc<Mark>>,
    },
    /// Removes those of all branches of a repository but the ones with these names.
    Forget {
        repository: RawPath,
        except: BTreeSet<String>,
    },
}

/// What became of the requests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Kept {
    /// The marks of a branch. What cannot be read is to be reviewed again.
    Read(Branch, InFiles),
    /// Some marks could not be written.
    Failed(String),
}

impl Work for KeepMarks {
    const NAME: &'static str = "keep what was reviewed";
    type Request = Keep;
    type Event = Kept;
    /// Why no marks are kept any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Keep, Kept>) -> Self::Answer {
        let files = place.files();
        while let Ok(first) = link.requests().recv() {
            // The last marks of a file are the ones that count.
            let mut writes = BTreeMap::new();
            for keep in std::iter::once(first).chain(link.requests().try_iter()) {
                match keep {
                    Keep::Read(branch) => {
                        let marks = self.read(files, &branch);
                        link.tell(Kept::Read(branch, marks));
                    }
                    Keep::Write { branch, file, mark } => {
                        writes.insert((branch, file), mark);
                    }
                    Keep::Forget { repository, except } => {
                        self.forget_others(files, &repository, &except);
                    }
                }
            }
            let results = (writes.into_iter())
                .map(|((branch, file), mark)| self.write(files, &branch, file, mark.as_deref()));
            // The rest is written too when one file cannot be.
            if let Err(error) = results.fold(Ok(()), io::Result::and) {
                link.tell(Kept::Failed(error.to_string()));
            }
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }

    fn unheard(told: Told<&Kept, &Self::Answer>) -> Option<String> {
        match told {
            Told::Event(Kept::Failed(reason)) | Told::Ended(Err(reason)) => Some(unkept(reason)),
            Told::Event(Kept::Read(..)) | Told::Ended(Ok(())) => None,
        }
    }
}

/// Tells the user that marks are lost.
pub(super) fn unkept(reason: &str) -> String {
    format!("Cannot store what was reviewed: {reason}")
}

impl KeepMarks {
    fn read(&self, files: &Files, branch: &Branch) -> InFiles {
        let folder = self.0.join(branch.folder());
        (files.read_dir(&folder).into_iter().flatten())
            .filter_map(|entry| read(files, &folder.join(entry.ok()?.name)))
            .collect()
    }

    fn write(
        &self,
        files: &Files,
        branch: &Branch,
        file: String,
        mark: Option<&Mark>,
    ) -> io::Result<()> {
        let name = format!("{}.json", digest(Path::new(&file)));
        let path = self.0.join(branch.folder()).join(name);
        let Some(mark) = mark else {
            return match files.remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        };
        let text = |text: &Text| text.as_deref().map(str::to_owned);
        let stored = Stored {
            schema: SCHEMA,
            file,
            old: text(&mark.old),
            new: text(&mark.new),
            facts: mark.facts.clone(),
        };
        StateStore::new(files, path).save(&stored).map(drop)
    }

    fn forget_others(&self, files: &Files, repository: &Path, except: &BTreeSet<String>) {
        let folder = self.0.join(digest(repository));
        let kept: BTreeSet<_> = (except.iter().map(|name| digest(Path::new(name)))).collect();
        for entry in files.read_dir(&folder).into_iter().flatten().flatten() {
            if !kept.contains(&*entry.name.to_string_lossy()) {
                // They only take room, and are looked for again with the next branch.
                let _ = files.remove_dir_all(&folder.join(entry.name));
            }
        }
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

fn read(files: &Files, path: &Path) -> Option<(String, Arc<Mark>)> {
    let bytes = files.read_up_to(path, MAX_FILE_BYTES).ok()?;
    let stored: Stored = serde_json::from_slice(&bytes).ok()?;
    let mark = Mark {
        old: stored.old.map(Arc::from),
        new: stored.new.map(Arc::from),
        facts: stored.facts,
    };
    (stored.schema == SCHEMA).then(|| (stored.file, Arc::new(mark)))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::repository::tests::{begin, carry_out, disk, git, init, place};
    use retrowork_host::work::Told;

    fn text(text: &str) -> Text {
        Some(text.into())
    }

    fn branch(root: &Path) -> Branch {
        Branch::of(&disk(), &gix::open(root).unwrap()).unwrap()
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
        // Does the requests, also when nobody listens any more.
        let keep = |requests: Vec<Keep>| {
            let (keeper, told) = begin(&place(), KeepMarks(folder.clone()));
            for request in requests {
                assert!(keeper.send(request));
            }
            drop(keeper);
            assert_eq!(told.into_iter().collect::<Vec<_>>(), [Told::Ended(Ok(()))]);
        };
        let topic = branch(&root);
        let write = |file: &str, mark: Option<&Mark>| Keep::Write {
            branch: topic.clone(),
            file: file.into(),
            mark: mark.cloned().map(Arc::new),
        };

        let mark = Mark {
            old: text("a\n"),
            new: None,
            facts: ["it has another name".into()].into(),
        };
        keep(vec![
            write("file:gone.rs", Some(&mark)),
            write("file:back.rs", Some(&mark)),
            write("file:back.rs", None),
        ]);
        let read = || {
            let (keeper, told) = begin(&place(), KeepMarks(folder.clone()));
            assert!(keeper.send(Keep::Read(topic.clone())));
            told.recv().unwrap()
        };
        let marks = InFiles::from([("file:gone.rs".to_owned(), Arc::new(mark))]);
        assert_eq!(read(), Told::Event(Kept::Read(topic.clone(), marks)));
        keep(vec![write("file:gone.rs", None)]);
        let none = Kept::Read(topic.clone(), InFiles::new());
        assert_eq!(read(), Told::Event(none));

        // Another worktree of the repository can have the branch, also while
        // Git moves its commits.
        git(&root, &["switch", "--detach"]);
        let other = directory.path().join("other");
        git(
            &root,
            &["worktree", "add", other.to_str().unwrap(), "topic/one"],
        );
        assert_eq!(branch(&other), topic);
        git(&other, &["switch", "--detach"]);
        let alone = branch(&other);
        assert_ne!(alone, topic);
        assert_ne!(alone, branch(&root));
        let rebase = gix::open(&other).unwrap().git_dir().join("rebase-merge");
        fs::create_dir(&rebase).unwrap();
        fs::write(rebase.join("head-name"), "refs/heads/topic/one\n").unwrap();
        assert_eq!(branch(&other), topic);

        // The marks go with the branch, once another one is reviewed.
        let forget = || {
            keep(vec![Keep::Forget {
                repository: topic.repository.clone(),
                except: carry_out(FindBranches(root.clone())).unwrap(),
            }])
        };
        forget();
        assert!(folder.join(topic.folder()).exists());
        fs::remove_dir_all(rebase).unwrap();
        git(&root, &["update-ref", "-d", "refs/heads/topic/one"]);
        forget();
        assert!(!folder.join(topic.folder()).exists());
    }

    #[test]
    fn a_failed_write_is_told_once_and_the_others_are_done() {
        let folder = tempfile::tempdir().unwrap();
        let topic = Branch::default();
        let write = |file: &str| Keep::Write {
            branch: topic.clone(),
            file: file.into(),
            mark: Some(Arc::new(Mark::default())),
        };
        // A folder is in the place of a file.
        let name = format!("{}.json", digest(Path::new("a")));
        fs::create_dir_all(folder.path().join(topic.folder()).join(name)).unwrap();
        let (keeper, told) = begin(&place(), KeepMarks(folder.path().to_owned()));
        assert!(keeper.send(write("a")) && keeper.send(write("b")));
        let failure = told.recv().unwrap();
        assert!(
            matches!(failure, Told::Event(Kept::Failed(_))),
            "{failure:?}"
        );
        // It is told once, and the others are written.
        assert!(keeper.send(write("c")) && keeper.send(Keep::Read(Branch::default())));
        assert!(matches!(told.recv().unwrap(), Told::Event(Kept::Read(..))));
        drop(keeper);
        assert_eq!(told.recv().unwrap(), Told::Ended(Ok(())));
        let marks = KeepMarks(folder.path().to_owned()).read(&disk(), &topic);
        assert_eq!(marks.into_keys().collect::<Vec<_>>(), ["b", "c"]);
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
