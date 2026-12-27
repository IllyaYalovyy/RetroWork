//! Everything that changed in a worktree since an older commit, whether it is
//! committed or not, and what the user reviewed of it.
//!
//! A single commit is shown in the same way. Its changes are taken out of the
//! files as the last commit has them, which gives the texts to compare with. So
//! the files stay the present ones that the user can edit, and lines that later
//! commits changed again are no longer changes of this one.

use std::{
    collections::{BTreeMap, BTreeSet},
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
    changes::{Staged, Whitespace, take_changes, without_older},
    review::{FileChange, ReviewFile},
};

use super::{
    marks::{Branch, Mark, Marks},
    repository::{Kind, path_from_git, sparse_parent},
    review::{Budget, LazyTexts, MAX_FILES, Stamp, Text, Texts, Worktree, changes, working_text},
};
use crate::navigation;

/// The commits of a branch that are offered one by one.
const MAX_COMMITS: usize = 12;
/// The commits that are looked through for those of a branch.
const MAX_WALKED: usize = 1_000;

/// An older commit to compare the files with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Since {
    /// The last commit that is also in the branch with this full name.
    Branch(String),
    Commit(ObjectId),
    /// The files without what this commit changed, so that they show only that.
    Only(ObjectId),
}

impl Since {
    /// Names it in the events of a review.
    pub(super) fn id(&self) -> String {
        match self {
            Self::Branch(name) => format!("branch:{name}"),
            Self::Commit(id) => format!("commit:{id}"),
            Self::Only(id) => format!("only:{id}"),
        }
    }

    /// The one with this [`id`](Self::id).
    pub(super) fn from_id(id: &str) -> Option<Self> {
        let commit = |id: &str| ObjectId::from_hex(id.as_bytes()).ok();
        match id.split_once(':')? {
            ("branch", name) => Some(Self::Branch(name.to_owned())),
            ("commit", id) => commit(id).map(Self::Commit),
            ("only", id) => commit(id).map(Self::Only),
            _ => None,
        }
    }

    /// A name for it that needs no repository.
    pub(super) fn label(&self) -> String {
        match self {
            Self::Branch(name) => short(name).to_owned(),
            Self::Commit(id) | Self::Only(id) => id.to_hex_with_len(7).to_string(),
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
            Self::Commit(id) | Self::Only(id) => Ok(vec![*id]),
        }
    }
}

/// The name of a branch without the folder that all of its kind are in.
pub(super) fn short(name: &str) -> &str {
    ["refs/heads/", "refs/remotes/"]
        .iter()
        .find_map(|folder| name.strip_prefix(folder))
        .unwrap_or(name)
}

/// The last commit of the branch with this full name.
pub(super) fn tip(repo: &gix::Repository, name: &str) -> Option<ObjectId> {
    let mut reference = repo.try_find_reference(name).ok()??;
    Some(reference.peel_to_id().ok()?.detach())
}

/// The full name of the remote branch that a local one follows.
pub(super) fn followed(repo: &gix::Repository, name: &str) -> Option<String> {
    let name = FullName::try_from(name).ok()?;
    let followed = repo.branch_remote_tracking_ref_name(name.as_ref(), Direction::Fetch)?;
    Some(followed.ok()?.as_bstr().to_string())
}

/// The full name of the branch that the others leave and return to.
pub(super) fn main_branch(repo: &gix::Repository) -> Option<String> {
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

/// What the user knows `commit` by when the branch with the full name `branch` is
/// put onto it: another branch that ends there, or else the start of its id.
pub(super) fn name_of(repo: &gix::Repository, commit: ObjectId, branch: &str) -> String {
    let main = main_branch(repo);
    let followed = [Some(branch), main.as_deref()].map(|name| followed(repo, name?));
    (main.iter().chain(followed.iter().flatten()))
        .find(|name| tip(repo, name) == Some(commit))
        .map_or_else(
            || commit.to_hex_with_len(7).to_string(),
            |name| short(name).to_owned(),
        )
}

/// The commits to offer in any case: where the branch left the main one, and
/// what was pushed of it.
fn usual(repo: &gix::Repository) -> Vec<Since> {
    let current = (repo.head_name().ok().flatten()).map(|name| name.as_bstr().to_string());
    let main = main_branch(repo).filter(|main| current.as_ref() != Some(main));
    let pushed = (current.as_ref())
        .and_then(|name| followed(repo, name))
        .filter(|name| tip(repo, name).is_some() && main.as_ref() != Some(name));
    let pushed = pushed.map(Since::Branch);
    main.map(Since::Branch).into_iter().chain(pushed).collect()
}

/// What tells a commit from others.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    subject: String,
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
                Since::Only(_) => format!("Commit {}: {}", title.id, title.subject),
            },
            detail: match since {
                Since::Only(_) => format!("{} of {}", title.id, title.day),
                _ => title.since(),
            },
            ahead: sources[0] != commit.id,
            commit: Some(commit.id),
            subject: title.subject,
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
            let marked = marks_in(marks, &self.branch, &compared.file);
            if marked != compared.marked {
                *compared = compared.with(marked);
            }
        }
    }

    pub(super) fn file(&mut self, id: &str) -> Option<&mut Compared> {
        (self.files.iter_mut()).find(|compared| compared.file.id == id)
    }
}

/// The marks in a file, which can be from before it was renamed.
fn marks_in(marks: &Marks, branch: &Branch, file: &ReviewFile) -> Option<Arc<Mark>> {
    let before = || {
        let old = Path::new(file.old_path.as_ref()?);
        marks.of(branch, &navigation::file_id(old))
    };
    marks.of(branch, &file.id).or_else(before)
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
    /// What changed that no lines show: the name of the file, whether it can be
    /// executed, or contents that cannot be shown.
    facts: BTreeSet<String>,
    marked: Option<Arc<Mark>>,
}

impl Compared {
    /// Tells what is left to review of `file`.
    fn new(
        mut file: ReviewFile,
        [base, working]: [Text; 2],
        facts: BTreeSet<String>,
        marked: Option<Arc<Mark>>,
    ) -> Self {
        let (kept, lines) = match &marked {
            Some(mark) if file.problem.is_none() => mark.apply(&base, &working),
            _ => (file.base.clone(), Staged::No),
        };
        let has_seen = |mark: &Arc<Mark>| facts.is_subset(&mark.facts);
        let has_lines = file.problem.is_none() && base != working;
        let state = match (lines, marked.as_ref().is_some_and(has_seen)) {
            (Staged::Yes, false) => Staged::Partly,
            (Staged::No, true) if !has_lines && !facts.is_empty() => Staged::Yes,
            (lines, _) => lines,
        };
        file.state = state;
        file.checked = kept;
        let mut open = file.clone();
        if state != Staged::No {
            open.state = Staged::No;
            open.base.clone_from(&file.checked);
            open.changes = changes(file.whitespace, &open.base, &open.working);
        }
        Self {
            file: Arc::new(file),
            open: Arc::new(open),
            base,
            working,
            facts,
            marked,
        }
    }

    /// The same file with other marks.
    fn with(&self, marked: Option<Arc<Mark>>) -> Self {
        let file = ReviewFile::clone(&self.file);
        let texts = [self.base.clone(), self.working.clone()];
        Self::new(file, texts, self.facts.clone(), marked)
    }

    /// Takes `text` for the one on disk, which is about to have it.
    pub(super) fn expect(&mut self, text: Arc<str>) {
        if self.file.problem.is_none() && self.working.as_ref() != Some(&text) {
            let mut file = ReviewFile::clone(&self.file);
            file.working = Some(text);
            if file.change == FileChange::Unchanged {
                file.change = FileChange::Modified;
            }
            let texts = [self.base.clone(), file.working.clone()];
            file.changes = changes(file.whitespace, &texts[0], &texts[1]);
            *self = Self::new(file, texts, self.facts.clone(), self.marked.clone());
        }
    }

    /// The marks once the changes that touch `lines` are reviewed, or all of
    /// them without lines. Returns `None` when the lines have no change.
    pub(super) fn check(&self, lines: Option<&[Range<usize>]>) -> Option<Mark> {
        let mut mark = self.mark();
        let mut is_all = true;
        if self.file.problem.is_none() {
            let seen = match (lines, &self.working) {
                (Some(lines), Some(text)) => {
                    let (kept, _) = mark.apply(&self.base, &self.working);
                    let (whitespace, kept) = (self.file.whitespace, kept.unwrap_or_default());
                    let next = take_changes(whitespace, &kept, text, lines)?;
                    // The user does not see what is left then.
                    if whitespace.line_changes(&next, text).is_empty() {
                        self.working.clone()
                    } else {
                        Some(next.into())
                    }
                }
                _ => self.working.clone(),
            };
            is_all = seen == self.working;
            mark = mark.next(&self.base, &self.working, seen);
        }
        // The user saw the rest of the file as well, once no lines are left.
        if is_all {
            mark.facts.extend(self.facts.iter().cloned());
        }
        Some(mark)
    }

    /// The marks without those of the changes that touch `lines` of the older
    /// text, or without all that this comparison shows. Returns `None` when none
    /// is left.
    pub(super) fn uncheck(&self, lines: Option<&[Range<usize>]>) -> Option<Mark> {
        let mut mark = self.mark();
        if self.file.problem.is_none() {
            let kept = lines.and_then(|_| mark.apply(&self.base, &self.working).0);
            let seen = match (lines, &self.base, kept) {
                (Some(lines), Some(base), Some(kept)) => {
                    let next = take_changes(self.file.whitespace, &kept, base, lines);
                    Some(next.map_or(kept, Arc::from))
                }
                _ => self.base.clone(),
            };
            mark = mark.next(&self.base, &self.working, seen);
        }
        if lines.is_none() {
            mark.facts.retain(|fact| !self.facts.contains(fact));
        }
        (mark.old != mark.new || !mark.facts.is_empty()).then_some(mark)
    }

    fn mark(&self) -> Mark {
        (self.marked.as_ref()).map_or_else(Mark::default, |mark| Mark::clone(mark))
    }
}

/// What a file is read from, and how it is compared. Files from equal sources are
/// equal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    whitespace: Whitespace,
    old: Option<(ObjectId, EntryMode)>,
    /// Where the file was, if that was another path.
    old_path: Option<PathBuf>,
    /// What the index has, if the file on disk is the same.
    stored: Option<ObjectId>,
    working: Option<Stamp>,
    conflicted: bool,
    /// Whether the worktree leaves the file out.
    sparse: bool,
    /// The file in the commit whose changes are shown alone, and in the last
    /// one. They tell what is left of these changes.
    alone: Option<[Option<ObjectId>; 2]>,
}

impl Source {
    /// Reads both texts, or tells why they cannot be shown.
    fn read(&self, root: &Path, path: &Path, texts: &mut Texts<'_>) -> Result<[Text; 2], String> {
        if self.sparse {
            return Err("The file is outside the sparse checkout of this worktree".into());
        }
        texts.check(root, path, self.old.is_none_or(|(_, mode)| mode.is_blob()))?;
        let old_path = self.old_path.as_deref().unwrap_or(path);
        let mut base = (self.old)
            .map(|(id, _)| texts.blob(id, old_path))
            .transpose()?;
        if let Some(ids) = self.alone {
            let [made, last] = ids.map(|id| id.map(|id| texts.blob(id, path)).transpose());
            base = without(base, made?, last?);
        }
        Ok([base, working_text(&root.join(path))?])
    }

    /// Whether there was no such file before.
    fn is_new(&self, same_text: bool) -> bool {
        self.old.is_none()
            && match self.alone {
                // Perhaps nothing is left of what the commit brought.
                Some([Some(_), _]) => !same_text,
                Some([None, last]) => last.is_none(),
                None => true,
            }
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
        let change = match &self.working {
            _ if self.conflicted => FileChange::Conflicted,
            None if !self.sparse => FileChange::Deleted,
            _ if self.is_new(same_text) => FileChange::Added,
            _ if self.old_path.is_some() => FileChange::Renamed,
            _ if same_text && !(checks_mode && self.changed_mode()) => FileChange::Unchanged,
            _ => FileChange::Modified,
        };
        let mut facts = BTreeSet::new();
        if let Some(old) = &self.old_path {
            facts.insert(format!("was {}", old.display()));
        }
        if checks_mode && self.changed_mode() {
            let runs = self.working.is_some_and(|now| now.is_executable());
            facts.insert(format!("executable: {runs}"));
        }
        if problem.is_some() {
            let id = |text: &Text| text.as_deref().unwrap_or("nothing").to_owned();
            facts.insert(format!("{} to {}", id(&base), id(&working)));
        }
        let file = ReviewFile {
            id: navigation::file_id(path),
            path: path.display().to_string(),
            old_path: (self.old_path.as_ref()).map(|path| path.display().to_string()),
            file: root.join(path),
            change,
            changes: changes(self.whitespace, &shown[0], &shown[1]),
            whitespace: self.whitespace,
            checked: None,
            state: Staged::No,
            discards: matches!(change, FileChange::Modified | FileChange::Unchanged)
                && problem.is_none(),
            problem,
            uses: None,
            measured: None,
            tried: None,
            merged: None,
            base: shown[0].clone(),
            working: shown[1].clone(),
        };
        Compared::new(file, [base, working], facts, None)
    }

    /// Whether the user may execute the file now but not before, or the other
    /// way round.
    fn changed_mode(&self) -> bool {
        (self.old.zip(self.working)).is_some_and(|((_, before), now)| {
            before.is_blob() && now.is_executable() != before.is_executable()
        })
    }
}

/// The text `last` of the last commit without what an older one changed in the
/// file, which it found as `old` and left as `made`.
fn without(old: Text, made: Text, last: Text) -> Text {
    match (made, last) {
        (Some(made), Some(last)) => {
            let rest = without_older(old.as_deref().unwrap_or_default(), &made, &last);
            // Without its lines there is no new file.
            (old.is_some() || !rest.is_empty()).then(|| rest.into())
        }
        // It deleted the file.
        (None, None) => old,
        // The file came back later, or went.
        (_, last) => last,
    }
}

/// Where the old texts of a comparison are.
struct Older<'r> {
    tree: gix::Tree<'r>,
    /// The trees of the commit whose changes are shown alone, and of the last
    /// commit.
    alone: Option<[gix::Tree<'r>; 2]>,
}

impl<'r> Older<'r> {
    fn read(repo: &'r gix::Repository, commit: ObjectId, is_alone: bool) -> gix::Result<Self> {
        let commit = repo.find_commit(commit)?;
        let tree = commit.tree()?;
        if !is_alone {
            return Ok(Self { tree, alone: None });
        }
        let before = match commit.parent_ids().next() {
            Some(parent) => parent.object()?.peel_to_commit()?.tree()?,
            None => repo.empty_tree(),
        };
        let last = repo.find_tree(repo.head_tree_id_or_empty()?.detach())?;
        Ok(Self {
            tree: before,
            alone: Some([tree, last]),
        })
    }
}

/// The id of the file at `path` in a tree.
fn id_at(tree: &gix::Tree<'_>, path: &Path) -> gix::Result<Option<ObjectId>> {
    let entry = tree.lookup_entry_by_path(path)?;
    Ok(entry.map(|entry| entry.object_id()))
}

/// The paths that differ between two trees, each with the one that it had in
/// the older tree if that was another.
type Paths = BTreeMap<PathBuf, Option<PathBuf>>;

/// Compares one worktree with older commits again and again. Only what changed
/// since the last time is read again.
#[derive(Default)]
pub(super) struct Comparer {
    choices: BTreeMap<Since, (Vec<ObjectId>, Choice)>,
    /// The commits of the branch between two others.
    own: Option<([ObjectId; 2], Vec<ObjectId>)>,
    /// What differs between two trees, for those that were compared last.
    paths: Vec<([ObjectId; 2], Paths)>,
    known: BTreeMap<PathBuf, (Source, Compared)>,
}

impl Comparer {
    /// The commits to offer in the worktree of `repo`, with the one that is
    /// `chosen`, and all commits that only its branch has, the first one first.
    /// Performs repository I/O.
    pub(super) fn choices(
        &mut self,
        repo: &gix::Repository,
        chosen: Option<&Since>,
    ) -> (Vec<Choice>, Vec<ObjectId>) {
        let usual = usual(repo);
        let mut choices: Vec<_> = usual.iter().map(|since| self.choice(repo, since)).collect();
        let start = (choices.iter().find(|choice| choice.ahead)).and_then(|choice| choice.commit);
        let own = start.and_then(|start| self.own_commits(repo, start));
        let own = own.unwrap_or_default();
        let first = own.iter().take(MAX_COMMITS).copied().map(Since::Only);
        for since in first.chain(chosen.cloned()) {
            if choices.iter().any(|choice| choice.since == since) {
                continue;
            }
            let mut choice = self.choice(repo, &since);
            let place = own.iter().position(|id| since == Since::Only(*id));
            if let Some(place) = place {
                let (number, count) = (place + 1, own.len());
                choice.label = format!("Commit {number} of {count}: {}", choice.subject);
            }
            choices.push(choice);
        }
        (self.choices).retain(|since, _| choices.iter().any(|choice| choice.since == *since));
        (choices, own)
    }

    /// The commits of the present branch that `start` does not have, the first
    /// one first. The ones that a merge brought in are not among them.
    fn own_commits(&mut self, repo: &gix::Repository, start: ObjectId) -> Option<Vec<ObjectId>> {
        let head = repo.head_commit().ok()?;
        let ids = [start, head.id];
        if let Some((known, own)) = &self.own
            && *known == ids
        {
            return Some(own.clone());
        }
        let walk = head.ancestors().first_parent_only().with_hidden([start]);
        let mut own = Vec::new();
        for commit in walk.all().ok()?.take(MAX_WALKED) {
            // The walk itself knows no other parent than the first one.
            let commit = commit.ok()?.object().ok()?;
            if commit.parent_ids().count() < 2 {
                own.push(commit.id);
            }
        }
        own.reverse();
        self.own = Some((ids, own.clone()));
        Some(own)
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
            subject: String::new(),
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
        let is_alone = matches!(since, Since::Only(_));
        Older::read(worktree.repo, commit, is_alone)
            .and_then(|older| self.read_since(worktree, texts, &older, marks))
            .map_err(|error| error.to_string())
    }

    fn read_since(
        &mut self,
        worktree: &Worktree<'_>,
        texts: &mut LazyTexts<'_>,
        older: &Older<'_>,
        marks: &Marks,
    ) -> gix::Result<Comparison> {
        let (root, repo) = (worktree.root, worktree.repo);
        let branch = worktree.branch.clone();
        let Older { tree: old, alone } = older;
        let (mut paths, moved) = match alone {
            Some([made, _]) => self.paths_of_commit(worktree, old, made)?,
            None => (self.changed_paths(worktree, old)?, BTreeMap::new()),
        };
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
            let made_path = moved.get(&path).unwrap_or(&path);
            let entry = old.lookup_entry_by_path(old_path.as_ref().unwrap_or(made_path))?;
            let index = worktree.entry(&path);
            let file = worktree.status.files.get(&path);
            let alone = match alone {
                Some([made, last]) => {
                    let last_path = file.and_then(|file| file.renamed_from.as_ref());
                    let last = id_at(last, last_path.unwrap_or(&path))?;
                    Some([id_at(made, made_path)?, last])
                }
                None => None,
            };
            let clean = file.is_none_or(|file| file.unstaged.is_none());
            let working = Stamp::of(&root.join(&path));
            let source = Source {
                whitespace: worktree.whitespace,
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
                alone,
            };
            // It came and went since then, or was never saved, or Git ignores it.
            let listed = index.is_some() || file.is_some_and(|file| file.change().is_some());
            let has_gone = source.old.is_none() && (source.working.is_none() || !listed);
            // The commit left the file there, and a later one deleted it.
            let went_later = source.working.is_none() && matches!(alone, Some([Some(_), None]));
            if has_gone || went_later {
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
            let marked = marks_in(marks, &branch, &compared.file);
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
        let mut paths = self.paths_between(repo, old, &head)?;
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

    /// The files that a commit changed from the tree `old` to its tree `made`,
    /// by the paths that they have now, and the paths in that commit of those
    /// that moved since then.
    fn paths_of_commit(
        &mut self,
        worktree: &Worktree<'_>,
        old: &gix::Tree<'_>,
        made: &gix::Tree<'_>,
    ) -> gix::Result<(Paths, BTreeMap<PathBuf, PathBuf>)> {
        let since = self.changed_paths(worktree, made)?.into_iter();
        let now: BTreeMap<_, _> = since.filter_map(|(now, was)| Some((was?, now))).collect();
        let mut paths = Paths::new();
        let mut moved = BTreeMap::new();
        for (path, from) in self.paths_between(worktree.repo, old, made)? {
            match now.get(&path) {
                Some(now) => {
                    paths.insert(now.clone(), from);
                    moved.insert(now.clone(), path);
                }
                None => drop(paths.insert(path, from)),
            }
        }
        Ok((paths, moved))
    }

    /// The files that differ between two trees.
    fn paths_between(
        &mut self,
        repo: &gix::Repository,
        old: &gix::Tree<'_>,
        new: &gix::Tree<'_>,
    ) -> gix::Result<Paths> {
        let ids = [old.id, new.id];
        if let Some((_, paths)) = self.paths.iter().find(|(known, _)| *known == ids) {
            return Ok(paths.clone());
        }
        let changes = repo.diff_tree_to_tree(old, new, None)?;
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
        let paths: Paths = paths.collect();
        // A single commit needs two of them.
        self.paths.truncate(1);
        self.paths.insert(0, (ids, paths.clone()));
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
                .read(&self.root, &status, None, &self.wanted, &self.marks)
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

        /// Takes all marks that the comparison shows in a file.
        fn unmark(&mut self, path: &str) {
            let mut comparison = self.compare();
            let id = navigation::file_id(Path::new(path));
            let mark = comparison.file(&id).unwrap().uncheck(None);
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
    fn a_file_is_reviewed_once_only_white_space_is_left() {
        let mut fixture = Fixture::new(&[("a.txt", "a {\n  b\n  c\n}\n")]);
        fixture.write("a.txt", "a {\n    b\n    new\n    c\n}\n");
        fixture.wanted.whitespace = Whitespace::Ignored;
        fixture.mark("a.txt", Some(2..3));
        let reviewed = [("a.txt".to_owned(), FileChange::Modified, Staged::Yes)];
        assert_eq!(fixture.listed(), reviewed);
        fixture.wanted.whitespace = Whitespace::Compared;
        assert_eq!(fixture.listed(), reviewed);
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
    fn a_single_commit_shows_what_is_left_of_its_changes() {
        let text = |words: &str| -> String {
            let words = words.split(' ');
            words.map(|word| format!("{word}\n")).collect()
        };
        let long = text("1 2 3 4 5 6 7 8 9");
        let mut fixture = Fixture::new(&[
            ("a.txt", &text("x one a two b three c four")),
            ("again.txt", "old\n"),
            ("gone.txt", "old\n"),
            ("later.txt", "old\n"),
        ]);
        fixture.write("a.txt", text("x 1 a two b three c 4"));
        fixture.write("again.txt", "new\n");
        fixture.write("came.txt", &long);
        fixture.write("came-and-went.txt", "new\n");
        git(&fixture.root, &["rm", "-q", "gone.txt"]);
        fixture.commit("First");
        fixture.write("a.txt", text("0 x 1 a 2 b three c IV"));
        fixture.write("again.txt", "newer\n");
        fixture.write("later.txt", "new\n");
        git(&fixture.root, &["rm", "-q", "came-and-went.txt"]);
        git(&fixture.root, &["mv", "came.txt", "moved.txt"]);
        fixture.write("moved.txt", format!("{long}10\n"));
        fixture.commit("Second");
        fixture.write("a.txt", text("0 x 1 a 2 b 3 c IV"));

        let commits = fixture.read().commits;
        assert_eq!(commits.len(), 2);
        let show = |fixture: &mut Fixture, commit| {
            fixture.wanted.since = Since::from_id(&Since::Only(commit).id());
        };
        show(&mut fixture, commits[0]);
        let row = |path: &str, change, state| (path.to_owned(), change, state);
        assert_eq!(
            fixture.listed(),
            [
                row("a.txt", FileChange::Modified, Staged::No),
                row("again.txt", FileChange::Modified, Staged::No),
                row("gone.txt", FileChange::Deleted, Staged::No),
                row("moved.txt", FileChange::Added, Staged::No),
            ]
        );
        // What is not committed is there, too, so an edit does not disappear
        // when it is saved. What came in the place of the four came later.
        let texts = ["0 x one a 2 b three c four IV", "0 x 1 a 2 b 3 c IV"].map(text);
        assert_eq!(fixture.left("a.txt"), Some(texts.into()));
        let texts = ["old\nnewer\n", "newer\n"].map(str::to_owned);
        assert_eq!(fixture.left("again.txt"), Some(texts.into()));
        assert_eq!(fixture.left("moved.txt").unwrap().0, "10\n");
        let labels = |fixture: &mut Fixture| {
            let choices = fixture.read().choices.into_iter();
            choices.map(|choice| choice.label).collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&mut fixture),
            ["main", "Commit 1 of 2: First", "Commit 2 of 2: Second"]
        );

        // A change that was reviewed in its commit is so in the branch.
        fixture.mark("a.txt", Some(2..3));
        fixture.mark("gone.txt", None);
        show(&mut fixture, commits[1]);
        assert_eq!(
            fixture.listed(),
            [
                row("a.txt", FileChange::Modified, Staged::No),
                row("again.txt", FileChange::Modified, Staged::No),
                row("came-and-went.txt", FileChange::Deleted, Staged::No),
                row("later.txt", FileChange::Modified, Staged::No),
                row("moved.txt", FileChange::Renamed, Staged::No),
            ]
        );
        fixture.wanted.since = Some(Since::Branch("refs/heads/main".into()));
        let states: Vec<_> = (fixture.listed().into_iter())
            .filter(|(_, _, state)| *state != Staged::No)
            .collect();
        assert_eq!(
            states,
            [
                row("a.txt", FileChange::Modified, Staged::Partly),
                row("gone.txt", FileChange::Deleted, Staged::Yes),
            ]
        );
        let (kept, _) = fixture.left("a.txt").unwrap();
        assert_eq!(kept, text("x 1 a two b three c four"));
    }

    #[test]
    fn a_branch_is_reviewed_once_all_its_commits_are() {
        let mut fixture = Fixture::new(&[("a.txt", "one\ntwo\nthree\n")]);
        // The second commit changes the line below the one of the first, and
        // the last one changes it again.
        for text in ["1\ntwo\nthree\n", "1\n2\nthree\n", "1\nII\nthree\n"] {
            fixture.write("a.txt", text);
            fixture.commit("Topic");
        }
        let mut views: Vec<_> = (fixture.read().commits.into_iter())
            .map(Since::Only)
            .collect();
        for commit in &views {
            fixture.wanted.since = Some(commit.clone());
            assert_eq!(fixture.listed()[0].2, Staged::No);
            fixture.mark("a.txt", None);
        }
        views.push(Since::Branch("refs/heads/main".into()));
        for view in views {
            fixture.wanted.since = Some(view);
            assert_eq!(fixture.listed()[0].2, Staged::Yes);
        }
    }

    #[test]
    fn marks_in_one_comparison_leave_those_that_others_show() {
        let text = |words: &str| -> String {
            let words = words.split(' ');
            words.map(|word| format!("{word}\n")).collect()
        };
        let mut fixture = Fixture::new(&[("a.txt", &text("1 2 3 4 5 6 7 8"))]);
        fixture.write("a.txt", text("1 2 a b c d 3 4 5 6 7 8"));
        fixture.commit("Add");
        // This corrects a line of the first commit, and changes another place.
        fixture.write("a.txt", text("1 2 a B c d 3 4 5 6 VII 8"));
        fixture.commit("Correct");
        git(&fixture.root, &["mv", "a.txt", "b.txt"]);
        fixture.commit("Rename");
        let branch = Since::Branch("refs/heads/main".into());
        let commits = fixture.read().commits.into_iter().map(Since::Only);
        let views: Vec<_> = commits.chain([branch]).collect();
        let show = |fixture: &mut Fixture, view: usize| {
            fixture.wanted.since = Some(views[view].clone());
        };
        let states = |fixture: &mut Fixture| {
            [0, 1, 2, 3].map(|view| {
                show(fixture, view);
                fixture.listed()[0].2
            })
        };
        let [no, partly, yes] = [Staged::No, Staged::Partly, Staged::Yes];
        let (add, correct, rename, branch) = (0, 1, 2, 3);
        assert_eq!(states(&mut fixture), [no; 4]);
        show(&mut fixture, add);
        fixture.mark("b.txt", None);
        assert_eq!(states(&mut fixture), [yes, no, no, partly]);
        let left = fixture.left("b.txt").unwrap().0;
        assert_eq!(left, text("1 2 a c d 3 4 5 6 7 8"));
        // One change of the second commit, seen in the whole branch.
        fixture.mark("b.txt", Some(10..11));
        assert_eq!(states(&mut fixture), [yes, partly, no, partly]);
        show(&mut fixture, correct);
        fixture.mark("b.txt", None);
        assert_eq!(states(&mut fixture), [yes, yes, no, partly]);
        // The new name is all that is left.
        show(&mut fixture, rename);
        fixture.mark("b.txt", None);
        assert_eq!(states(&mut fixture), [yes; 4]);
        show(&mut fixture, correct);
        fixture.unmark("b.txt");
        assert_eq!(states(&mut fixture), [yes, no, yes, partly]);
        show(&mut fixture, rename);
        fixture.unmark("b.txt");
        assert_eq!(states(&mut fixture), [yes, no, no, partly]);
        show(&mut fixture, branch);
        fixture.unmark("b.txt");
        assert_eq!(states(&mut fixture), [no; 4]);
    }

    #[test]
    fn a_merge_is_no_commit_to_review() {
        let mut fixture = Fixture::new(&[("a.txt", "old\n"), ("b.txt", "old\n")]);
        fixture.write("a.txt", "new\n");
        fixture.commit("Topic");
        git(&fixture.root, &["switch", "-q", "main"]);
        fixture.write("b.txt", "new\n");
        fixture.commit("Main");
        git(&fixture.root, &["switch", "-q", "topic"]);
        git(&fixture.root, &["merge", "-q", "--no-edit", "main"]);
        fixture.write("a.txt", "newer\n");
        fixture.commit("Last");
        let choices = fixture.read().choices.into_iter();
        let labels: Vec<_> = choices.map(|choice| choice.label).collect();
        let expected = ["main", "Commit 1 of 2: Topic", "Commit 2 of 2: Last"];
        assert_eq!(labels, expected);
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
        let alone = ("Commit 1 of 1: Topic".to_owned(), false);
        assert_eq!(offered(&mut fixture), [("main".to_owned(), true), alone]);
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
        assert_eq!(
            labels[..3],
            ["main", "origin/topic", "Commit 1 of 1: Topic"]
        );
        assert!(labels[3].ends_with(" Topic"), "{}", labels[3]);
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
