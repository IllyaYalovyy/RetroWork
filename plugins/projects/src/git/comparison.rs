//! Everything that changed in a worktree since an older commit, whether it is
//! committed or not, and what the user reviewed of it.

use std::{
    collections::BTreeMap,
    error::Error,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use gix::{
    ObjectId,
    bstr::ByteSlice as _,
    date::time::format::SHORT,
    index::entry::Flags,
    object::tree::diff::ChangeDetached,
    objs::tree::EntryMode,
    refs::{FullName, TargetRef},
    remote::Direction,
};
use retrowork_platform::{
    changes::{Staged, take_changes},
    review::{FileChange, ReviewFile},
};

use super::{
    marks::{Branch, Mark, Marks},
    repository::{Kind, path_from_git, sparse_parent},
    review::{Budget, LazyTexts, MAX_FILES, Stamp, Text, Texts, Worktree, changes, working_text},
};
use crate::navigation;

/// An older commit to compare the files with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Since {
    /// The last commit that is also in the branch with this full name.
    Branch(String),
    Commit(ObjectId),
}

impl Since {
    /// Names it in the events of a review.
    pub(super) fn id(&self) -> String {
        match self {
            Self::Branch(name) => format!("branch:{name}"),
            Self::Commit(id) => format!("commit:{id}"),
        }
    }

    /// The one with this [`id`](Self::id).
    pub(super) fn from_id(id: &str) -> Option<Self> {
        match id.split_once(':')? {
            ("branch", name) => Some(Self::Branch(name.to_owned())),
            ("commit", id) => Some(Self::Commit(ObjectId::from_hex(id.as_bytes()).ok()?)),
            _ => None,
        }
    }

    /// A name for it that needs no repository.
    pub(super) fn label(&self) -> String {
        match self {
            Self::Branch(name) => short(name).to_owned(),
            Self::Commit(id) => id.to_hex_with_len(7).to_string(),
        }
    }

    /// The commits that decide which one it is.
    fn sources(&self, repo: &gix::Repository) -> Result<Vec<ObjectId>, Box<dyn Error>> {
        match self {
            Self::Branch(name) => {
                let there =
                    tip(repo, name).ok_or_else(|| format!("There is no {}", short(name)))?;
                // A local branch may be behind the one that it follows.
                let followed = followed(repo, name).and_then(|name| tip(repo, &name));
                let head = repo.head_id()?.detach();
                Ok([head, there].into_iter().chain(followed).collect())
            }
            Self::Commit(id) => Ok(vec![*id]),
        }
    }
}

/// The name of a branch without the folder that all of its kind are in.
fn short(name: &str) -> &str {
    ["refs/heads/", "refs/remotes/"]
        .iter()
        .find_map(|folder| name.strip_prefix(folder))
        .unwrap_or(name)
}

/// The last commit of the branch with this full name.
fn tip(repo: &gix::Repository, name: &str) -> Option<ObjectId> {
    let mut reference = repo.try_find_reference(name).ok()??;
    Some(reference.peel_to_id().ok()?.detach())
}

/// The full name of the remote branch that a local one follows.
fn followed(repo: &gix::Repository, name: &str) -> Option<String> {
    let name = FullName::try_from(name).ok()?;
    let followed = repo.branch_remote_tracking_ref_name(name.as_ref(), Direction::Fetch)?;
    Some(followed.ok()?.as_bstr().to_string())
}

/// The full name of the branch that the others leave and return to.
fn main_branch(repo: &gix::Repository) -> Option<String> {
    let remote = (repo.try_find_reference("refs/remotes/origin/HEAD").ok()).flatten();
    let named = remote.and_then(|head| match head.target() {
        TargetRef::Symbolic(name) => {
            let name = name.as_bstr().to_str().ok()?;
            Some(name.strip_prefix("refs/remotes/origin/")?.to_owned())
        }
        TargetRef::Object(_) => None,
    });
    (named.as_deref().into_iter().chain(["main", "master"]))
        .flat_map(|name| ["heads", "remotes/origin"].map(|folder| format!("refs/{folder}/{name}")))
        .find(|name| tip(repo, name).is_some())
}

/// The commits to offer: where the branch left the main one, what was pushed
/// of it, and the one that the user chose.
fn offered(repo: &gix::Repository, chosen: Option<&Since>) -> Vec<Since> {
    let current = (repo.head_name().ok().flatten()).map(|name| name.as_bstr().to_string());
    let main = main_branch(repo).filter(|main| current.as_ref() != Some(main));
    let pushed = (current.as_ref())
        .and_then(|name| followed(repo, name))
        .filter(|name| tip(repo, name).is_some());
    let mut offered = Vec::new();
    for since in (main.into_iter().chain(pushed).map(Since::Branch)).chain(chosen.cloned()) {
        if !offered.contains(&since) {
            offered.push(since);
        }
    }
    offered
}

/// What tells a commit from others.
pub(super) struct Title {
    pub(super) id: String,
    pub(super) day: String,
    pub(super) subject: String,
}

impl Title {
    pub(super) fn of(commit: &gix::Commit<'_>) -> gix::Result<Self> {
        Ok(Self {
            id: commit.short_id()?.to_string(),
            day: commit.time()?.format_or_unix(SHORT),
            subject: commit.message()?.summary().to_string(),
        })
    }

    /// Says that a comparison starts there.
    pub(super) fn since(&self) -> String {
        format!("Since {} of {}: {}", self.id, self.day, self.subject)
    }
}

/// An older commit that a review offers to compare with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub(super) since: Since,
    pub(super) label: String,
    /// Which commit it is now, or why there is none.
    pub(super) detail: String,
    /// Whether the present branch has commits that this branch has not.
    pub(super) ahead: bool,
    commit: Option<ObjectId>,
}

impl Choice {
    fn read(
        repo: &gix::Repository,
        since: &Since,
        sources: &[ObjectId],
    ) -> Result<Self, Box<dyn Error>> {
        let id = match sources {
            [only] => *only,
            [head, others @ ..] => (repo.merge_bases_many(*head, others)?.first())
                .ok_or("It has no commit in common with this branch")?
                .detach(),
            [] => return Err("There is no commit".into()),
        };
        let commit = repo.find_object(id)?.peel_to_commit()?;
        let title = Title::of(&commit)?;
        Ok(Self {
            since: since.clone(),
            label: match since {
                Since::Branch(_) => since.label(),
                Since::Commit(_) => format!("{} {}", title.id, title.subject),
            },
            detail: title.since(),
            ahead: sources[0] != commit.id,
            commit: Some(commit.id),
        })
    }
}

/// The files of a worktree that changed since an older commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Comparison {
    /// The branch that the marks belong to.
    pub(super) branch: Branch,
    pub(super) files: Vec<Compared>,
    /// Which files are missing from the list.
    pub(super) note: Option<String>,
}

impl Comparison {
    /// Takes over the marks that changed since the files were read.
    pub(super) fn follow(&mut self, marks: &Marks) {
        for compared in &mut self.files {
            let marked = Marked::of(marks, &self.branch, &compared.file);
            if marked != compared.marked {
                *compared = compared.with(marked);
            }
        }
    }

    pub(super) fn file(&mut self, id: &str) -> Option<&mut Compared> {
        (self.files.iter_mut()).find(|compared| compared.file.id == id)
    }
}

/// The marks in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Marked {
    mark: Arc<Mark>,
    /// Whether they are from before the file was renamed.
    renamed: bool,
}

impl Marked {
    fn of(marks: &Marks, branch: &Branch, file: &ReviewFile) -> Option<Self> {
        if let Some(mark) = marks.of(branch, &file.id) {
            return Some(Self {
                mark,
                renamed: false,
            });
        }
        let old = navigation::file_id(Path::new(file.old_path.as_ref()?));
        Some(Self {
            mark: marks.of(branch, &old)?,
            renamed: true,
        })
    }
}

/// A file of a comparison, with what the user reviewed of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Compared {
    /// The file with all changes. Those that were reviewed are checked.
    pub(super) file: Arc<ReviewFile>,
    /// The file with what is left to review.
    pub(super) open: Arc<ReviewFile>,
    /// The text that the file is compared with, and the one on disk. For a
    /// file that cannot be shown they only tell one content from another.
    base: Text,
    working: Text,
    marked: Option<Marked>,
}

impl Compared {
    /// Tells what is left to review of `file`.
    fn new(mut file: ReviewFile, base: Text, working: Text, marked: Option<Marked>) -> Self {
        let whole = |mark: &Mark| mark.old == base && mark.new == working;
        let (kept, state) = match &marked {
            Some(Marked { mark, renamed }) if file.problem.is_none() => {
                match mark.apply(&base, &working) {
                    // The new name was not reviewed yet.
                    (kept, Staged::Yes) if *renamed => (kept, Staged::Partly),
                    applied => applied,
                }
            }
            Some(Marked { mark, .. }) if whole(mark) => (None, Staged::Yes),
            _ => (file.base.clone(), Staged::No),
        };
        file.state = state;
        file.checked = kept;
        let mut open = file.clone();
        if state != Staged::No {
            open.state = Staged::No;
            open.base.clone_from(&file.checked);
            open.changes = changes(&open.base, &open.working);
        }
        Self {
            file: Arc::new(file),
            open: Arc::new(open),
            base,
            working,
            marked,
        }
    }

    /// The same file with other marks.
    fn with(&self, marked: Option<Marked>) -> Self {
        let file = ReviewFile::clone(&self.file);
        Self::new(file, self.base.clone(), self.working.clone(), marked)
    }

    /// Takes `text` for the one on disk, which is about to have it.
    pub(super) fn expect(&mut self, text: Arc<str>) {
        if self.file.problem.is_none() && self.working.as_ref() != Some(&text) {
            let mut file = ReviewFile::clone(&self.file);
            file.working = Some(text);
            if file.change == FileChange::Unchanged {
                file.change = FileChange::Modified;
            }
            let (base, working) = (self.base.clone(), file.working.clone());
            file.changes = changes(&base, &working);
            *self = Self::new(file, base, working, self.marked.clone());
        }
    }

    /// The marks once the changes that touch `lines` are reviewed, or all of
    /// them without lines. Returns `None` when the lines have no change.
    pub(super) fn check(&self, lines: Option<&[Range<usize>]>) -> Option<Mark> {
        if self.file.problem.is_some() {
            return Some(Mark {
                old: self.base.clone(),
                new: self.working.clone(),
            });
        }
        let mark = self.mark();
        let seen = match (lines, &self.working) {
            (Some(lines), Some(text)) => {
                let (kept, _) = mark.apply(&self.base, &self.working);
                Some(take_changes(kept.as_deref().unwrap_or_default(), text, lines)?.into())
            }
            _ => self.working.clone(),
        };
        Some(mark.next(&self.base, seen))
    }

    /// The marks without those of the changes that touch `lines` of the older
    /// text, or without all of them. Returns `None` when none is left.
    pub(super) fn uncheck(&self, lines: Option<&[Range<usize>]>) -> Option<Mark> {
        let mark = self.mark();
        let (Some(lines), Some(base), (Some(kept), _)) =
            (lines, &self.base, mark.apply(&self.base, &self.working))
        else {
            return None;
        };
        let seen = take_changes(&kept, base, lines).map_or(kept, Arc::from);
        Some(mark.next(&self.base, Some(seen))).filter(|next| next.old != next.new)
    }

    fn mark(&self) -> Mark {
        (self.marked.as_ref()).map_or_else(Mark::default, |marked| Mark::clone(&marked.mark))
    }
}

/// What a file is read from. Files from equal sources are equal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    old: Option<(ObjectId, EntryMode)>,
    /// Where the file was, if that was another path.
    old_path: Option<PathBuf>,
    /// What the index has, if the file on disk is the same.
    stored: Option<ObjectId>,
    working: Option<Stamp>,
    conflicted: bool,
    /// Whether the worktree leaves the file out.
    sparse: bool,
}

impl Source {
    /// Reads both texts, or tells why they cannot be shown.
    fn read(&self, root: &Path, path: &Path, texts: &mut Texts<'_>) -> Result<[Text; 2], String> {
        if self.sparse {
            return Err("The file is outside the sparse checkout of this worktree".into());
        }
        texts.check(root, path, self.old.is_none_or(|(_, mode)| mode.is_blob()))?;
        let old_path = self.old_path.as_deref().unwrap_or(path);
        let base = (self.old).map(|(id, _)| texts.blob(id, old_path));
        Ok([base.transpose()?, working_text(&root.join(path))?])
    }

    /// Describes the file from the `texts` that were read, or the reason why
    /// there are none.
    fn describe(
        &self,
        root: &Path,
        path: &Path,
        texts: Result<[Text; 2], String>,
        checks_mode: bool,
    ) -> Compared {
        let (shown, problem) = match texts {
            Ok(texts) => (texts, None),
            Err(problem) => ([None, None], Some(problem)),
        };
        let [base, working] = if problem.is_none() {
            shown.clone()
        } else {
            let stamp = || Some(format!("{:?}", self.working.as_ref()?));
            let working = self.stored.map(|id| id.to_string()).or_else(stamp);
            [self.old.map(|(id, _)| id.to_string()), working].map(|id| id.map(Arc::from))
        };
        let same_text = match problem {
            Some(_) => self.old.is_some_and(|(id, _)| self.stored == Some(id)),
            None => base == working,
        };
        let change = match (&self.old, &self.working) {
            _ if self.conflicted => FileChange::Conflicted,
            (_, None) if !self.sparse => FileChange::Deleted,
            (None, _) => FileChange::Added,
            _ if self.old_path.is_some() => FileChange::Renamed,
            _ if same_text && !(checks_mode && self.changed_mode()) => FileChange::Unchanged,
            _ => FileChange::Modified,
        };
        let file = ReviewFile {
            id: navigation::file_id(path),
            path: path.display().to_string(),
            old_path: (self.old_path.as_ref()).map(|path| path.display().to_string()),
            file: root.join(path),
            change,
            changes: changes(&shown[0], &shown[1]),
            checked: None,
            state: Staged::No,
            discards: matches!(change, FileChange::Modified | FileChange::Unchanged)
                && problem.is_none(),
            problem,
            uses: None,
            measured: None,
            tried: None,
            base: shown[0].clone(),
            working: shown[1].clone(),
        };
        Compared::new(file, base, working, None)
    }

    /// Whether the user may execute the file now but not before, or the other
    /// way round.
    fn changed_mode(&self) -> bool {
        (self.old.zip(self.working)).is_some_and(|((_, before), now)| {
            before.is_blob() && now.is_executable() != before.is_executable()
        })
    }
}

/// The paths that differ between two trees, each with the one that it had in
/// the older tree if that was another.
type Paths = BTreeMap<PathBuf, Option<PathBuf>>;

/// Compares one worktree with older commits again and again. Only what changed
/// since the last time is read again.
#[derive(Default)]
pub(super) struct Comparer {
    choices: BTreeMap<Since, (Vec<ObjectId>, Choice)>,
    paths: Option<([ObjectId; 2], Paths)>,
    known: BTreeMap<PathBuf, (Source, Compared)>,
}

impl Comparer {
    /// The commits to offer in the worktree of `repo`, with the one that is
    /// `chosen`. Performs repository I/O.
    pub(super) fn choices(
        &mut self,
        repo: &gix::Repository,
        chosen: Option<&Since>,
    ) -> Vec<Choice> {
        let offered = offered(repo, chosen);
        self.choices.retain(|since, _| offered.contains(since));
        offered
            .iter()
            .map(|since| self.choice(repo, since))
            .collect()
    }

    fn choice(&mut self, repo: &gix::Repository, since: &Since) -> Choice {
        let mut read = || {
            let sources = since.sources(repo)?;
            if let Some((known, choice)) = self.choices.get(since)
                && *known == sources
            {
                return Ok(choice.clone());
            }
            let choice = Choice::read(repo, since, &sources)?;
            (self.choices).insert(since.clone(), (sources, choice.clone()));
            Ok(choice)
        };
        read().unwrap_or_else(|problem: Box<dyn Error>| Choice {
            since: since.clone(),
            label: since.label(),
            detail: problem.to_string(),
            ahead: false,
            commit: None,
        })
    }

    /// Reads the files of `worktree` that changed `since` a commit, and those
    /// that stay listed. Performs repository I/O.
    pub(super) fn read(
        &mut self,
        worktree: &Worktree<'_>,
        texts: &mut LazyTexts<'_>,
        since: &Since,
        marks: &Marks,
    ) -> Result<Comparison, String> {
        let choice = self.choice(worktree.repo, since);
        let commit = choice.commit.ok_or(choice.detail)?;
        self.read_since(worktree, texts, commit, marks)
            .map_err(|error| error.to_string())
    }

    fn read_since(
        &mut self,
        worktree: &Worktree<'_>,
        texts: &mut LazyTexts<'_>,
        commit: ObjectId,
        marks: &Marks,
    ) -> gix::Result<Comparison> {
        let (root, repo) = (worktree.root, worktree.repo);
        let branch = Branch::of(repo)?;
        marks.load(repo, &branch);
        let old = repo.find_commit(commit)?.tree()?;
        let mut paths = self.changed_paths(worktree, &old)?;
        let count = paths.len();
        while paths.len() > MAX_FILES {
            paths.pop_last();
        }
        for path in worktree.keep {
            paths.entry(path.clone()).or_default();
        }

        let checks_mode = repo.config_snapshot().boolean("core.fileMode") != Some(false);
        let mut files = Vec::new();
        let mut known = BTreeMap::new();
        let mut budget = Budget::default();
        for (path, old_path) in paths {
            let entry = old.lookup_entry_by_path(old_path.as_ref().unwrap_or(&path))?;
            let index = worktree.entry(&path);
            let file = worktree.status.files.get(&path);
            let clean = file.is_none_or(|file| file.unstaged.is_none());
            let working = Stamp::of(&root.join(&path));
            let source = Source {
                old_path: old_path.filter(|_| entry.is_some()),
                old: entry.map(|entry| (entry.object_id(), entry.mode())),
                stored: index.filter(|_| clean).map(|entry| entry.id),
                conflicted: file.is_some_and(|file| file.unstaged == Some(Kind::Conflicted)),
                sparse: working.is_none()
                    && index.map_or_else(
                        || sparse_parent(worktree.index, &path),
                        |entry| entry.flags.contains(Flags::SKIP_WORKTREE),
                    ),
                working,
            };
            // It came and went since then, or was never saved, or Git ignores it.
            let listed = index.is_some() || file.is_some_and(|file| file.change().is_some());
            if source.old.is_none() && (source.working.is_none() || !listed) {
                continue;
            }
            let mut compared = match self.known.remove(&path) {
                Some((read, compared)) if read == source => compared,
                _ => {
                    let read = match budget.check() {
                        Ok(()) => source.read(root, &path, texts.get()?),
                        Err(problem) => Err(problem),
                    };
                    source.describe(root, &path, read, checks_mode)
                }
            };
            let marked = Marked::of(marks, &branch, &compared.file);
            if marked != compared.marked {
                compared = compared.with(marked);
            }
            let kept = &compared.file.checked;
            budget.spend(&[&compared.base, &compared.working, kept]);
            let changed = compared.file.change != FileChange::Unchanged;
            if changed || worktree.keep.contains(&path) {
                files.push(compared.clone());
            }
            known.insert(path, (source, compared));
        }
        self.known = known;
        Ok(Comparison {
            note: worktree.note(count, files.iter().map(|compared| &compared.file)),
            branch,
            files,
        })
    }

    /// The paths of the files that may differ between the tree `old` and the
    /// worktree. Those that a commit changed come from the trees, and the rest
    /// from the status of the worktree.
    fn changed_paths(
        &mut self,
        worktree: &Worktree<'_>,
        old: &gix::Tree<'_>,
    ) -> gix::Result<Paths> {
        let repo = worktree.repo;
        let head = repo.find_tree(repo.head_tree_id_or_empty()?.detach())?;
        let ids = [old.id, head.id];
        if self.paths.as_ref().is_none_or(|(known, _)| *known != ids) {
            let changes = repo.diff_tree_to_tree(old, &head, None)?;
            let files = changes
                .iter()
                .filter(|change| !change.entry_mode().is_tree());
            let paths = files.map(|change| {
                let from = match change {
                    ChangeDetached::Rewrite {
                        source_location,
                        copy: false,
                        ..
                    } => Some(path_from_git(source_location.as_bstr())),
                    _ => None,
                };
                (path_from_git(change.location()), from)
            });
            self.paths = Some((ids, paths.collect()));
        }
        let mut paths = (self.paths.as_ref()).map_or_else(Paths::new, |(_, paths)| paths.clone());
        for (path, file) in worktree.changed_files() {
            let from = file.renamed_from.as_ref();
            let older = paths.get(from.map_or(path, PathBuf::as_path)).cloned();
            let older = older.flatten().or_else(|| from.cloned());
            if let Some(from) = from
                && !worktree.status.files.contains_key(from)
            {
                paths.remove(from);
            }
            paths.insert(path.to_owned(), older.filter(|older| older != path));
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::{
        repository::tests::{git, init, snapshot},
        review::{Reader, Snapshot, Wanted},
    };

    /// A repository on a branch, and what a review reads of it.
    struct Fixture {
        root: PathBuf,
        reader: Reader,
        marks: Marks,
        wanted: Wanted,
        _directory: tempfile::TempDir,
    }

    impl Fixture {
        /// Commits `files` to `main`, and goes on with a branch from there.
        fn new(files: &[(&str, &str)]) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            init(&root);
            let fixture = Self {
                root,
                reader: Reader::default(),
                marks: Marks::default(),
                wanted: Wanted {
                    since: Some(Since::Branch("refs/heads/main".into())),
                    ..Wanted::default()
                },
                _directory: directory,
            };
            for (path, text) in files {
                fixture.write(path, text);
            }
            fixture.commit("Base");
            git(&fixture.root, &["switch", "-c", "topic"]);
            fixture
        }

        fn write(&self, path: &str, text: impl AsRef<[u8]>) {
            fs::write(self.root.join(path), text).unwrap();
        }

        fn commit(&self, message: &str) {
            git(&self.root, &["add", "."]);
            git(&self.root, &["commit", "-m", message]);
        }

        fn read(&mut self) -> Snapshot {
            let status = snapshot(&self.root);
            (self.reader)
                .read(&self.root, &status, &self.wanted, &self.marks)
                .unwrap()
        }

        fn compare(&mut self) -> Comparison {
            self.read().since.unwrap().1.unwrap()
        }

        /// Each file with what happened to it and how much of it is reviewed.
        fn listed(&mut self) -> Vec<(String, FileChange, Staged)> {
            let files = self.compare().files;
            (files.iter())
                .map(|compared| &compared.file)
                .map(|file| (file.path.clone(), file.change, file.state))
                .collect()
        }

        /// Marks the changes that touch `lines` of a file, or all of them.
        fn mark(&mut self, path: &str, lines: Option<Range<usize>>) {
            let mut comparison = self.compare();
            let id = navigation::file_id(Path::new(path));
            let lines = lines.as_ref().map(std::slice::from_ref);
            let mark = comparison.file(&id).unwrap().check(lines);
            assert!(mark.is_some(), "nothing to mark in {path}");
            self.marks.set(&comparison.branch, &id, mark);
        }

        /// The base and the text of what is left to review in a file.
        fn left(&mut self, path: &str) -> Option<(String, String)> {
            let id = navigation::file_id(Path::new(path));
            let mut comparison = self.compare();
            let compared = comparison.file(&id).unwrap();
            let open = (compared.file.state != Staged::Yes).then_some(&compared.open)?;
            let text = |text: &Text| text.as_deref().unwrap_or("-").to_owned();
            Some((text(&open.base), text(&open.working)))
        }
    }

    #[test]
    fn a_comparison_has_what_is_committed_staged_and_saved() {
        let mut fixture = Fixture::new(&[
            ("committed.txt", "old\n"),
            ("staged.txt", "old\n"),
            ("saved.txt", "old\n"),
            ("back.txt", "old\n"),
            ("gone.txt", "old\n"),
            ("same.txt", "old\n"),
            ("a.txt", "one\ntwo\nthree\nfour\n"),
        ]);
        fixture.write("committed.txt", "new\n");
        fixture.write("back.txt", "new\n");
        fixture.write("came-and-went.txt", "new\n");
        fixture.write("image.png", [0, 1]);
        git(&fixture.root, &["rm", "-q", "gone.txt"]);
        git(&fixture.root, &["mv", "a.txt", "b.txt"]);
        fixture.commit("Topic");
        fixture.write("staged.txt", "new\n");
        git(&fixture.root, &["add", "staged.txt"]);
        git(&fixture.root, &["mv", "b.txt", "c.txt"]);
        fixture.write("saved.txt", "new\n");
        fixture.write("back.txt", "old\n");
        fixture.write("fresh.txt", "new\n");
        fs::remove_file(fixture.root.join("came-and-went.txt")).unwrap();

        let row = |path: &str, change| (path.to_owned(), change, Staged::No);
        assert_eq!(
            fixture.listed(),
            [
                row("c.txt", FileChange::Renamed),
                row("committed.txt", FileChange::Modified),
                row("fresh.txt", FileChange::Added),
                row("gone.txt", FileChange::Deleted),
                row("image.png", FileChange::Added),
                row("saved.txt", FileChange::Modified),
                row("staged.txt", FileChange::Modified),
            ]
        );
        let mut comparison = fixture.compare();
        let mut file = |path: &str| {
            let id = navigation::file_id(Path::new(path));
            Arc::clone(&comparison.file(&id).unwrap().file)
        };
        assert_eq!(file("c.txt").old_path.as_deref(), Some("a.txt"));
        assert_eq!(file("image.png").problem.as_deref(), Some("Binary file"));
        let committed = file("committed.txt");
        assert_eq!(committed.base.as_deref(), Some("old\n"));
        assert_eq!(committed.working.as_deref(), Some("new\n"));
        assert!(committed.discards && !file("fresh.txt").discards);

        // A file that the user asked for is listed without a change, unless Git
        // ignores it.
        fixture.write(".git/info/exclude", "ignored.txt\n");
        fixture.write("ignored.txt", "new\n");
        let kept = ["back.txt", "ignored.txt", "same.txt", "saved.txt"];
        fixture.wanted.keep = kept.map(PathBuf::from).into();
        let listed = fixture.listed().into_iter();
        let kept: Vec<_> = (listed.map(|(path, change, _)| (path, change)))
            .filter(|(path, _)| kept.contains(&path.as_str()))
            .collect();
        let row = |path: &str, change| (path.to_owned(), change);
        assert_eq!(
            kept,
            [
                row("back.txt", FileChange::Unchanged),
                row("same.txt", FileChange::Unchanged),
                row("saved.txt", FileChange::Modified),
            ]
        );
    }

    #[test]
    fn marks_outlast_commits_and_a_rebase_but_not_new_edits() {
        let base: String = (1..=20).map(|line| format!("{line}\n")).collect();
        let mut fixture = Fixture::new(&[("list.txt", &base), ("other.txt", "old\n")]);
        let first = base.replace("2\n3\n", "2\nthree\n");
        let both = first.replace("18\n", "eighteen\n");
        fixture.write("list.txt", &both);
        fixture.mark("list.txt", Some(2..3));
        assert_eq!(fixture.listed()[0].2, Staged::Partly);
        assert_eq!(fixture.left("list.txt"), Some((first, both.clone())));
        fixture.mark("list.txt", None);
        assert_eq!(fixture.left("list.txt"), None);

        // The same text in a commit, and on top of another one.
        fixture.commit("Topic");
        assert_eq!(fixture.listed()[0].2, Staged::Yes);
        git(&fixture.root, &["switch", "-q", "main"]);
        let moved = format!("0\n{base}");
        fixture.write("list.txt", &moved);
        fixture.commit("Main");
        git(&fixture.root, &["switch", "-q", "topic"]);
        git(&fixture.root, &["rebase", "-q", "main"]);
        assert_eq!(fixture.listed()[0].2, Staged::Yes);
        assert_eq!(fixture.compare().files.len(), 1);

        // Only the new edit is left.
        let now = format!("0\n{}", both.replace("10\n", "ten\n"));
        fixture.write("list.txt", &now);
        assert_eq!(
            fixture.left("list.txt"),
            Some((format!("0\n{both}"), now.clone()))
        );
        let mut comparison = fixture.compare();
        let id = navigation::file_id(Path::new("list.txt"));
        let compared = comparison.file(&id).unwrap();
        let third = 3..4;
        let taken = compared.uncheck(Some(std::slice::from_ref(&third)));
        assert_eq!(compared.uncheck(None), None);
        fixture.marks.set(&comparison.branch, &id, taken);
        let (kept, _) = fixture.left("list.txt").unwrap();
        assert_eq!(kept, moved.replace("18\n", "eighteen\n"));
    }

    #[test]
    fn a_renamed_or_unreadable_file_is_reviewed_again_when_it_changes() {
        let mut fixture = Fixture::new(&[("a.txt", "one\ntwo\nthree\nfour\n")]);
        fixture.write("a.txt", "one\n2\nthree\nfour\n");
        fixture.write("image.png", [0, 1]);
        fixture.commit("Topic");
        fixture.mark("a.txt", None);
        fixture.mark("image.png", None);
        let states = |fixture: &mut Fixture| {
            let states = fixture.listed().into_iter().map(|(_, _, state)| state);
            states.collect::<Vec<_>>()
        };
        assert_eq!(states(&mut fixture), [Staged::Yes, Staged::Yes]);

        // What was seen under the old name does not cover the new one.
        git(&fixture.root, &["mv", "a.txt", "b.txt"]);
        fixture.write("image.png", [0, 2]);
        assert_eq!(states(&mut fixture), [Staged::Partly, Staged::No]);
        let left = "one\n2\nthree\nfour\n".to_owned();
        assert_eq!(fixture.left("b.txt"), Some((left.clone(), left)));
        fixture.mark("b.txt", None);
        fixture.mark("image.png", None);
        assert_eq!(states(&mut fixture), [Staged::Yes, Staged::Yes]);
        fixture.commit("Rename");
        assert_eq!(states(&mut fixture)[0], Staged::Yes);
    }

    #[test]
    fn the_usual_commits_to_compare_with_are_offered() {
        let mut fixture = Fixture::new(&[("a.txt", "old\n")]);
        let offered = |fixture: &mut Fixture| {
            let choices = fixture.read().choices.into_iter();
            let choices = choices.map(|choice| (choice.label, choice.ahead));
            choices.collect::<Vec<_>>()
        };
        assert_eq!(offered(&mut fixture), [("main".to_owned(), false)]);
        fixture.write("a.txt", "new\n");
        fixture.commit("Topic");
        assert_eq!(offered(&mut fixture), [("main".to_owned(), true)]);
        let snapshot = fixture.read();
        assert!(snapshot.head.unwrap().ends_with(": Topic"));
        assert!(snapshot.choices[0].detail.ends_with(": Base"));

        // A pushed branch is offered too, and the commit that the user chose.
        let root = fixture.root.clone();
        git(&root, &["config", "remote.origin.url", "."]);
        let refs = "+refs/heads/*:refs/remotes/origin/*";
        git(&root, &["config", "remote.origin.fetch", refs]);
        git(&root, &["update-ref", "refs/remotes/origin/topic", "topic"]);
        git(&root, &["branch", "-q", "-u", "origin/topic"]);
        let head = gix::open(&root).unwrap().head_id().unwrap().detach();
        fixture.wanted.chosen = Some(Since::Commit(head));
        fixture.wanted.since = Since::from_id(&Since::Commit(head).id());
        let labels: Vec<_> = offered(&mut fixture)
            .into_iter()
            .map(|(label, _)| label)
            .collect();
        assert_eq!(labels[..2], ["main", "origin/topic"]);
        assert!(labels[2].ends_with(" Topic"), "{}", labels[2]);
        assert!(fixture.compare().files.is_empty());

        // On the main branch there is no other one to come back to.
        git(&root, &["switch", "-q", "main"]);
        fixture.wanted = Wanted {
            since: Some(Since::Branch("refs/heads/gone".into())),
            ..Wanted::default()
        };
        let snapshot = fixture.read();
        assert_eq!(snapshot.choices, []);
        let problem = snapshot.since.unwrap().1.unwrap_err();
        assert_eq!(problem, "There is no gone");
    }
}
