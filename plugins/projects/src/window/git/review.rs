//! The review of a worktree: a document that shows its changed files. The user
//! edits and undoes the changes there, stages those since the last commit, and
//! marks those since an older one as reviewed.

use std::{
    cell::RefCell,
    ops::Range,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
};

use retrowork_editor::{DOCUMENT_SOURCE, DefaultStyle};
use retrowork_platform::{
    CommandDefinition, Document, DocumentFactory, DocumentKind, GutterClick, MenuContext,
    NativeValue, OpenRequest, OpenedDocument, Settings, SourceStyle,
    changes::{Staged, Whitespace, compare_merged, take_changes},
    document_session::SourceEvent,
    review::{
        BaseKind, Boxes, FileChange, ReviewBase, ReviewCommand, ReviewEvent, ReviewFile,
        ReviewModel, ReviewPlace, ReviewTests, ReviewUses, TriedChange, TriedChanges,
    },
};

use super::{
    affected,
    compare::{self, CHOOSE},
    conflicts::{conflicts_first, review_merge},
    order::ReadingOrder,
    reviewed::Comparison,
    trials::{self, Trying},
    uses::Uses,
    watching::Read,
    *,
};
use crate::{
    git::{
        comparison::{Choice, Difference, Since},
        marks::Branch,
        mutation::{Target, Write, WriteIndex},
        review::{Snapshot, Text, Wanted, changes},
        reviewed::Compared,
        without::News,
    },
    window::coverage::{self, Coverage, Gap},
};

/// The kind of a review. Its resource is the root of the worktree.
pub(super) const KIND: &str = "git.review";
/// Opens the review at the file the user is in.
pub(super) const REVIEW: &str = "git.review";

const READING: &str = "Reading the changes…";

/// Asks an open review to go to the file with this id, and there to a
/// zero-based line of the working text.
#[derive(Clone, Debug, PartialEq)]
struct ShowFile(String, Option<usize>);

/// Asks an open review to go to the first conflict that an operation of Git just
/// left, once that was read.
#[derive(Clone, Debug, PartialEq)]
struct ShowConflict;

/// Asks an open review to compare the files with something else, and to go to a
/// file then if that is among the changes.
#[derive(Clone, Debug, PartialEq)]
struct ShowSince(Base, Option<ShowFile>);

/// What a review compares the files with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Base {
    #[default]
    Commit,
    Index,
    Since(Since),
}

impl Base {
    /// Names it in events.
    pub(super) fn id(&self) -> String {
        match self {
            Self::Commit => "commit".into(),
            Self::Index => "index".into(),
            Self::Since(since) => since.id(),
        }
    }

    pub(super) fn from_id(id: &str) -> Option<Self> {
        match id {
            "commit" => Some(Self::Commit),
            "index" => Some(Self::Index),
            _ => Since::from_id(id).map(Self::Since),
        }
    }
}

/// How far a write to the index is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Waiting,
    Writing,
    /// Done with the write of this number.
    Written(u64),
}

/// A staged state that the user asked for. The review shows it at once and
/// until a snapshot that was read after the write takes its place.
#[derive(Clone)]
struct Asked {
    staged: Text,
    in_index: Staged,
    write: Write,
    progress: Progress,
}

impl Asked {
    /// `file` as it is once this is staged.
    fn apply(&self, file: &ReviewFile, base: &Base) -> ReviewFile {
        let mut file = file.clone();
        file.state = self.in_index;
        file.checked.clone_from(&self.staged);
        if file.merged.is_some() {
            file.change = match (file.state, file.change) {
                (Staged::No, _) => FileChange::Conflicted,
                (_, FileChange::Conflicted) => FileChange::Modified,
                (_, change) => change,
            };
            return file;
        }
        if *base == Base::Index {
            file.base.clone_from(&self.staged);
            file.state = Staged::No;
            file.changes = changes(file.whitespace, &file.base, &file.working);
        }
        file
    }
}

/// The files with an answer to what is left to review of them. That takes long for large
/// texts, so it is found out elsewhere.
#[derive(Default)]
struct Finding {
    /// The question, until its answer is here.
    running: Option<Running>,
    /// The answers that are in no comparison yet, by the ids of the files.
    found: BTreeMap<String, Compared>,
    /// Why there is no answer.
    problem: Option<String>,
}

#[derive(Default)]
struct State {
    /// What was read last, or why that failed. The changes since an older commit are not
    /// in it, but in `comparison`.
    snapshot: Option<Result<Snapshot, String>>,
    /// The number of that reading.
    shown: u64,
    /// The changes since the older commit that was asked for then, with what the user
    /// reviewed of them.
    comparison: Option<(Since, Result<Comparison, String>)>,
    finding: Finding,
    /// The branch that the base is for.
    branch: Option<Branch>,
    base: Base,
    /// The commit that takes the place of `base` as soon as the changes since
    /// then were read.
    next: Option<Since>,
    /// The file to go to in the changes since the commit, once they were read.
    awaited: Option<ShowFile>,
    /// Whether to go to the first conflict with the next snapshot.
    awaits_conflict: bool,
    /// The commit that the user chose beside the ones that are offered.
    chosen: Option<Since>,
    /// Whether a comparison with an older commit only shows what is left to
    /// review.
    hides_reviewed: bool,
    whitespace: Whitespace,
    /// The ids of the files with unsaved edits, which nobody reviewed yet.
    unsaved: BTreeSet<String>,
    /// The ids of the index entries that the staged texts are from.
    entries: BTreeMap<String, Option<String>>,
    asked: BTreeMap<String, Asked>,
    /// The file the user was in when its changes were committed or discarded
    /// elsewhere. It does not stay listed without changes.
    done: Option<String>,
    uses: Option<Uses>,
    order: ReadingOrder,
    coverage: Coverage,
    /// What the tests say without single changes, by file.
    tried: BTreeMap<PathBuf, Arc<TriedChanges>>,
    /// The runs of the tests that tell more of that.
    trying: Option<Trying>,
    reveal: Option<ReviewPlace>,
    style: SourceStyle,
    model: Rc<ReviewModel>,
}

impl State {
    /// Brings the model up to date with the rest.
    fn refresh(&mut self) {
        let mut model = ReviewModel {
            is_reading: self.next.is_some(),
            whitespace: self.whitespace,
            reveal: self.reveal.clone(),
            style: self.style.clone(),
            ..ReviewModel::default()
        };
        let read = self.snapshot.as_ref().and_then(|read| read.as_ref().ok());
        (model.bases, model.base) = self.bases(read);
        match (&self.snapshot, &self.base) {
            (None, _) => model.empty_hint = READING.into(),
            (Some(Err(reason)), _) => model.empty_hint.clone_from(reason),
            (Some(Ok(snapshot)), Base::Commit) => {
                self.show_uncommitted(&snapshot.commit, snapshot, &mut model);
            }
            (Some(Ok(snapshot)), Base::Index) => {
                self.show_uncommitted(&snapshot.index, snapshot, &mut model);
            }
            (Some(Ok(_)), Base::Since(since)) => self.show_since(since, &mut model),
        }
        self.order.sort(&mut model.files, |file| &file.file);
        // The user has to decide these before anything else.
        (model.files).sort_by_key(|file| file.merged.is_none());
        for file in &mut model.files {
            let measured = self.coverage.of(&file.file).map(Arc::clone);
            let tried = self.tried.get(&file.file).map(Arc::clone);
            if measured.is_some() || tried.is_some() {
                let file = Arc::make_mut(file);
                (file.measured, file.tried) = (measured, tried);
            }
        }
        model.tests = self.coverage.has_tests.then(|| ReviewTests {
            run: CommandId::literal(affected::TEST),
            measure: (self.coverage.has_coverage).then(|| CommandId::literal(affected::MEASURE)),
            next: CommandId::literal(coverage::NEXT_UNCOVERED),
            try_changes: CommandId::literal(trials::TRY),
            stop: CommandId::literal(trials::STOP),
            trying: self.trying.as_ref().map(|trying| trying.progress),
        });
        if let Some(uses) = &mut self.uses
            && let Some(Ok(snapshot)) = &self.snapshot
        {
            model.files = uses.arrange(model.files);
            if let Some((file, line)) = uses.enter(&model.files, &snapshot.kept) {
                self.reveal = Some(next_place(self.reveal.as_ref(), file, Some(line)));
                model.reveal.clone_from(&self.reveal);
            }
            model.uses = Some(uses.shown(&model.files));
        }
        if *self.model != model {
            self.model = Rc::new(model);
        }
    }

    /// What the files can be compared with, and the position of what they are
    /// compared with now.
    fn bases(&self, read: Option<&Snapshot>) -> (Vec<ReviewBase>, usize) {
        let base = |base: Base, label: &str, detail: &str| ReviewBase {
            id: base.id(),
            label: label.into(),
            detail: detail.into(),
        };
        let head = read.map_or("", |snapshot| {
            (snapshot.head.as_deref()).unwrap_or("There is no commit yet")
        });
        let mut bases = vec![
            base(Base::Commit, "Last commit", head),
            base(
                Base::Index,
                "Staged",
                "Since what is staged for the next commit",
            ),
        ];
        bases.extend(
            read.iter()
                .flat_map(|snapshot| &snapshot.choices)
                .map(|choice| {
                    let since = Base::Since(choice.since.clone());
                    base(since, &choice.label, &choice.detail)
                }),
        );
        let id = self.base.id();
        let at = bases.iter().position(|base| base.id == id);
        let at = at.unwrap_or_else(|| {
            // It was chosen just now, or is not offered on this branch.
            if let Base::Since(since) = &self.base {
                bases.push(base(self.base.clone(), &since.label(), ""));
            }
            bases.len() - 1
        });
        bases.push(ReviewBase {
            id: CHOOSE.into(),
            label: "Another branch or commit…".into(),
            detail: String::new(),
        });
        (bases, at)
    }

    fn show_uncommitted(
        &self,
        files: &[Arc<ReviewFile>],
        snapshot: &Snapshot,
        model: &mut ReviewModel,
    ) {
        model.boxes = Boxes::Stage;
        model.files = (files.iter())
            .map(|file| match self.asked.get(&file.id) {
                Some(asked) => Arc::new(asked.apply(file, &self.base)),
                None => Arc::clone(file),
            })
            .collect();
        model.note.clone_from(&snapshot.note);
        model.merge = snapshot.merge.as_deref().map(review_merge);
        model.empty_hint = if self.base == Base::Index && !snapshot.commit.is_empty() {
            "Every change is staged. Compare with the last commit to see them.".into()
        } else {
            "There is nothing to review: no file differs from the last commit.".into()
        };
    }

    fn show_since(&self, since: &Since, model: &mut ReviewModel) {
        if matches!(since, Since::Only(_)) {
            let steps = [compare::PREVIOUS_COMMIT, compare::NEXT_COMMIT];
            model.steps = Some(steps.map(CommandId::literal));
            model.base_kind = BaseKind::Commit;
        }
        model.boxes = Boxes::Review;
        model.hides_reviewed = self.hides_reviewed;
        let read = self.comparison.as_ref().filter(|(read, _)| read == since);
        let files = match read {
            None => return model.empty_hint = READING.into(),
            Some((_, Err(reason))) => return model.empty_hint.clone_from(reason),
            Some((_, Ok(comparison))) => {
                model.note.clone_from(&comparison.note);
                &comparison.files
            }
        };
        let changed = (files.iter()).map(|compared| &compared.file);
        let changed = changed.filter(|file| file.change != FileChange::Unchanged);
        let left = |file: &ReviewFile| file.state != Staged::Yes || self.unsaved.contains(&file.id);
        let count = changed.clone().count();
        model.progress = Some((changed.filter(|file| !left(file)).count(), count));
        let used = |id: &str| self.uses.as_ref().is_some_and(|uses| uses.are_in(id));
        model.files = if self.hides_reviewed {
            model.reviewed = (files.iter())
                .filter(|compared| compared.file.state != Staged::No)
                .map(|compared| Arc::clone(&compared.file))
                .collect();
            (files.iter())
                .filter(|compared| left(&compared.file) || used(&compared.file.id))
                .map(|compared| Arc::clone(&compared.open))
                .collect()
        } else {
            (files.iter())
                .map(|compared| Arc::clone(&compared.file))
                .collect()
        };
        model.empty_hint = if count == 0 && model.base_kind == BaseKind::Commit {
            "Nothing is left of the changes of this commit.".into()
        } else if count == 0 {
            "There is nothing to review: no file differs from this commit.".into()
        } else {
            "You reviewed every change.".into()
        };
    }

    /// Goes to the file that the user asked for together with a commit, once it
    /// is known what differs since then. Perhaps nothing does in this file.
    fn go_to_awaited(&mut self) {
        let Some(ShowFile(id, line)) = self.awaited.take_if(|_| self.next.is_none()) else {
            return;
        };
        let Some(comparison) = self.comparison() else {
            self.awaited = Some(ShowFile(id, line));
            return;
        };
        if let Some(state) = comparison.file(&id).map(|compared| compared.file.state) {
            self.hides_reviewed &= state == Staged::No;
            self.reveal = Some(next_place(self.reveal.as_ref(), id, line));
        }
    }

    /// Goes to the first conflict if the user waits for that.
    fn go_to_conflict(&mut self) {
        if !std::mem::take(&mut self.awaits_conflict) {
            return;
        }
        let Some(Ok(snapshot)) = &self.snapshot else {
            return;
        };
        let is_left = |file: &&Arc<ReviewFile>| file.change == FileChange::Conflicted;
        let mut files: Vec<_> = snapshot.commit.iter().filter(is_left).collect();
        self.order.sort(&mut files, |file| &file.file);
        if let Some(file) = files.first() {
            let place = next_place(self.reveal.as_ref(), file.id.clone(), None);
            (self.base, self.next, self.reveal) = (Base::Commit, None, Some(place));
        }
    }

    /// The comparison with an older commit that is shown.
    fn comparison(&mut self) -> Option<&mut Comparison> {
        let (Some((read, comparison)), Base::Since(since)) = (&mut self.comparison, &self.base)
        else {
            return None;
        };
        comparison.as_mut().ok().filter(|_| read == since)
    }

    /// Shows the uses `next` in place of others, which it returns. The files
    /// that were only listed for those go, unless they have unsaved edits.
    fn replace_uses(&mut self, next: Option<Uses>) -> Option<Uses> {
        let uses = std::mem::replace(&mut self.uses, next)?;
        let stays = |file: &ReviewFile| {
            file.change != FileChange::Unchanged
                || !uses.brought(&file.id)
                || self.unsaved.contains(&file.id)
                || self.uses.as_ref().is_some_and(|next| next.are_in(&file.id))
        };
        if let Some(Ok(snapshot)) = &mut self.snapshot {
            snapshot.commit.retain(|file| stays(file));
            snapshot.index.retain(|file| stays(file));
        }
        if let Some((_, Ok(comparison))) = &mut self.comparison {
            comparison.files.retain(|compared| stays(&compared.file));
        }
        Some(uses)
    }
}

/// What to offer beside `choices` so that `base` is offered, too.
fn beside(choices: &[Choice], base: &Base) -> Option<Since> {
    match base {
        Base::Since(since) if choices.iter().all(|choice| choice.since != *since) => {
            Some(since.clone())
        }
        _ => None,
    }
}

/// What a review starts with: the last choice for this branch, or else the last
/// commit. With nothing to commit there may still be a branch to review. What Git
/// left to the user can only be decided beside the last commit.
fn first_base(snapshot: &Snapshot, marks: &Marks) -> Base {
    if snapshot.merge.is_some() {
        return Base::Commit;
    }
    let is_there = |base: &Base| match base {
        // A rebase replaces the commits.
        Base::Since(Since::Only(id)) => snapshot.commits.contains(id),
        _ => true,
    };
    let last = marks.base(&snapshot.branch);
    let last = last.and_then(|id| Base::from_id(&id)).filter(is_there);
    let base = last.unwrap_or_default();
    let ahead = snapshot.choices.iter().find(|choice| choice.ahead);
    match (&base, ahead) {
        (Base::Commit | Base::Index, Some(choice)) if snapshot.commit.is_empty() => {
            Base::Since(choice.since.clone())
        }
        _ => base,
    }
}

/// The place in the file `id` to go to after `last`.
fn next_place(last: Option<&ReviewPlace>, id: String, line: Option<usize>) -> ReviewPlace {
    ReviewPlace {
        number: last.map_or(0, |place| place.number) + 1,
        file: id,
        line,
    }
}

/// An open review of one worktree. It lives as long as its document.
pub(super) struct Review {
    pub(super) root: PathBuf,
    state: RefCell<State>,
}

impl Review {
    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.state.borrow_mut();
        let result = change(&mut state);
        state.refresh();
        result
    }

    /// The file `id` as the review shows it now.
    pub(super) fn file(&self, id: &str) -> Option<Arc<ReviewFile>> {
        let state = self.state.borrow();
        state.model.files.iter().find(|file| file.id == id).cloned()
    }

    /// Whether the file `id` stays listed while the user is in it, also once
    /// it has no changes left. That keeps undo at hand.
    fn keeps(&self, id: &str) -> bool {
        let state = self.state.borrow();
        state.done.as_deref() != Some(id) && state.model.files.iter().any(|file| file.id == id)
    }

    /// The files that stay listed although Git may call them unchanged, which
    /// are the one that the user works in and those with unsaved edits. The
    /// ids of the latter come second.
    fn files_in_use(&self, shell: &Shell) -> (BTreeSet<RawPath>, BTreeSet<String>) {
        let front = shell.active_document().map(|document| document.id);
        let (mut files, mut unsaved) = (BTreeSet::new(), BTreeSet::new());
        for document in shell.documents() {
            let Some(path) = (document.backing_file())
                .filter(|_| document.kind.as_str() == DOCUMENT_SOURCE)
                .and_then(|file| file.strip_prefix(&self.root).ok())
            else {
                continue;
            };
            let id = navigation::file_id(path);
            let session = document.provider.session();
            let dirty = session.is_some_and(|session| session.status().dirty);
            if dirty || front == Some(document.id) && self.keeps(&id) {
                files.insert(path.into());
            }
            if dirty {
                unsaved.insert(id);
            }
        }
        (files, unsaved)
    }

    /// What the review shows, if its check marks tell what the user reviewed.
    pub(super) fn marked(&self) -> Option<Rc<ReviewModel>> {
        let model = &self.state.borrow().model;
        (model.boxes == Boxes::Review).then(|| Rc::clone(model))
    }

    /// How much of a listed file the user reviewed, which never includes
    /// unsaved edits.
    pub(super) fn reviewed(&self, file: &ReviewFile) -> Staged {
        match file.state {
            Staged::Yes if self.state.borrow().unsaved.contains(&file.id) => Staged::Partly,
            state => state,
        }
    }

    /// Whether a checked change is one that the next commit has.
    fn stages(&self) -> bool {
        self.state.borrow().model.boxes == Boxes::Stage
    }

    /// The text that a listed file is compared with.
    pub(super) fn base_of(&self, file: &Path) -> Option<Arc<str>> {
        let path = file.strip_prefix(&self.root).ok()?;
        self.file(&navigation::file_id(path))?.base.clone()
    }

    /// The text of the file `id` in the last commit.
    fn committed(&self, id: &str) -> Option<Arc<str>> {
        let state = self.state.borrow();
        let snapshot = state.snapshot.as_ref()?.as_ref().ok()?;
        let file = snapshot.commit.iter().find(|file| file.id == id)?;
        file.base.clone()
    }

    /// Goes to a line of the file `id`, or to its first change, with the base
    /// that lists the file.
    fn show(&self, id: String, line: Option<usize>) {
        self.update(|state| {
            let lists = |files: &[Arc<ReviewFile>]| files.iter().any(|file| file.id == id);
            let is_merged = |snapshot: &Snapshot| {
                let mut files = snapshot.commit.iter();
                files.any(|file| file.id == id && file.merged.is_some())
            };
            if matches!(state.base, Base::Since(_))
                && matches!(&state.snapshot, Some(Ok(snapshot)) if is_merged(snapshot))
            {
                (state.base, state.next) = (Base::Commit, None);
            } else if !lists(&state.model.files) {
                if (state.comparison()).is_some_and(|comparison| comparison.file(&id).is_some()) {
                    state.hides_reviewed = false;
                } else if let Some(Ok(snapshot)) = &state.snapshot
                    && lists(&snapshot.commit)
                {
                    state.base = Base::Commit;
                }
            }
            state.reveal = Some(next_place(state.reveal.as_ref(), id, line));
        });
    }

    /// What Git left to the user in the worktree, once that was read.
    pub(super) fn merge(&self) -> Option<Option<Arc<Merge>>> {
        let state = self.state.borrow();
        Some(state.snapshot.as_ref()?.as_ref().ok()?.merge.clone())
    }

    /// The files that differ from the older commit that they are compared with,
    /// also the reviewed ones that are hidden. `None` if they are compared with
    /// the last commit or were not read yet.
    pub(super) fn files_since(&self) -> Option<Vec<PathBuf>> {
        let mut state = self.state.borrow_mut();
        let files = (state.comparison()?.files.iter()).map(|compared| &compared.file);
        let changed = files.filter(|file| file.change != FileChange::Unchanged);
        let old = |file: &ReviewFile| Some(self.root.join(file.old_path.as_ref()?));
        Some(
            changed
                .flat_map(|file| std::iter::once(file.file.clone()).chain(old(file)))
                .collect(),
        )
    }

    /// Whether it is known for a listed file what its tests check.
    fn is_measured(&self) -> bool {
        let state = self.state.borrow();
        (state.model.files.iter()).any(|file| file.measured.is_some() || file.tried.is_some())
    }

    pub(super) fn model(&self) -> Rc<ReviewModel> {
        Rc::clone(&self.state.borrow().model)
    }

    pub(super) fn is_trying(&self) -> bool {
        self.state.borrow().trying.is_some()
    }

    /// Shows how far the runs of the tests are, or `None` once they ended. What
    /// they told is still shown then.
    pub(super) fn show_trying(&self, trying: Option<Trying>) {
        self.update(|state| state.trying = trying);
    }

    /// Takes what the runs of the tests tell.
    pub(super) fn hear_of_trials(&self, news: News) {
        self.update(|state| {
            let Some(trying) = state.trying.as_mut() else {
                return;
            };
            match news {
                News::Begins(files, count) => {
                    trying.progress.1 = count;
                    state.tried = std::mem::take(&mut trying.texts);
                    state.tried.retain(|file, _| files.contains(file));
                }
                News::Tried(file, change) => {
                    trying.progress.0 += 1;
                    if let Some(tried) = state.tried.get_mut(&file) {
                        Arc::make_mut(tried).changes.push(change);
                    }
                }
            }
        });
    }

    /// Ends the runs of the tests. Returns how many changes no test notices, and
    /// how many were tried.
    pub(super) fn tried_all(&self) -> (usize, usize) {
        let counts = {
            let state = self.state.borrow();
            let tried = state.tried.values().flat_map(|tried| &tried.changes);
            let unnoticed = tried.clone().filter(|tried| tried.is_unnoticed());
            (unnoticed.count(), tried.count())
        };
        self.show_trying(None);
        counts
    }

    /// Goes to the next gap of this kind, or of any, or to the one before.
    fn go_to_gap(&self, shell: &mut Shell, forward: bool, kind: Option<Gap>) -> Result<(), String> {
        if !self.is_measured() {
            return Err(coverage::NOT_MEASURED.into());
        }
        let model = self.model();
        let mut places = Vec::new();
        for (index, file) in model.files.iter().enumerate() {
            let gaps = gaps(file, shell).into_iter();
            let wanted = gaps.filter(|(_, gap)| kind.is_none_or(|kind| kind == *gap));
            places.extend(wanted.map(|(line, gap)| ((index, line), gap)));
        }
        // A change can have both gaps.
        places.dedup_by_key(|(place, _)| *place);
        let here = shell.active_document().and_then(|document| {
            let path = document.backing_file()?;
            let index = model.files.iter().position(|file| file.file == path)?;
            Some((index, shell.cursor(document.id)?.line.checked_sub(1)?))
        });
        let side = |(_, (place, _)): &(usize, &((usize, usize), Gap))| Some(*place).cmp(&here);
        let next = coverage::neighbor(places.iter().enumerate(), side, forward);
        let (at, ((index, line), kind)) =
            next.ok_or("The tests check every change that was measured")?;
        let is_same = places.iter().all(|(_, gap)| gap == kind);
        let what = match kind {
            Gap::Uncovered if is_same => "Uncovered",
            Gap::Unnoticed if is_same => "Unnoticed",
            _ => "Untested",
        };
        shell.set_status(format!("{what} change {} of {}", at + 1, places.len()));
        self.show(model.files[*index].id.clone(), Some(*line));
        Ok(())
    }

    /// Shows where something is used, or hides that if it is shown already.
    fn show_uses(&self, asked: &ReviewUses, shell: &mut Shell) {
        let shown = (self.state.borrow().uses.as_ref()).is_some_and(|uses| uses.are_of(asked));
        if shown {
            return self.hide_uses(shell);
        }
        let message = self.update(|state| {
            let uses = Uses::new(asked, &self.root, shell, state.uses.as_ref());
            let message = uses.summary();
            state.replace_uses(Some(uses));
            message
        });
        shell.set_status(message);
    }

    /// Shows nothing but the changes again. A user who is in a file that goes
    /// away returns to where they left the changes.
    fn hide_uses(&self, shell: &mut Shell) {
        let active = shell.active_document().and_then(Document::backing_file);
        let active =
            (active.and_then(|file| file.strip_prefix(&self.root).ok())).map(navigation::file_id);
        self.update(|state| {
            let Some(uses) = state.replace_uses(None) else {
                return;
            };
            if active.is_some_and(|id| uses.brought(&id)) {
                let (file, line) = uses.from();
                state.reveal = Some(next_place(state.reveal.as_ref(), file, Some(line)));
            }
        });
        shell.set_status("The review shows only the changes again");
    }

    fn ask(&self, id: &str, staged: Option<Arc<str>>, in_index: Staged, write: Write) {
        self.update(|state| {
            let asked = Asked {
                staged,
                in_index,
                write,
                progress: Progress::Waiting,
            };
            state.asked.insert(id.to_owned(), asked);
        });
    }

    /// Takes the next staged state to write, with the id of the entry that it
    /// was made from.
    fn next_write(&self) -> Option<(String, Write, Option<String>)> {
        let mut state = self.state.borrow_mut();
        let State { asked, entries, .. } = &mut *state;
        let (id, next) =
            (asked.iter_mut()).find(|(_, asked)| asked.progress == Progress::Waiting)?;
        next.progress = Progress::Writing;
        let expected = entries.get(id).cloned().flatten();
        Some((id.clone(), next.write.clone(), expected))
    }

    /// Takes note of a finished write. After a failure the review shows what
    /// is staged really.
    fn finish_write(&self, id: &str, number: u64, result: Result<Option<String>, String>) {
        self.update(|state| match result {
            Ok(entry) => {
                state.entries.insert(id.to_owned(), entry);
                if let Some(asked) = state.asked.get_mut(id)
                    && asked.progress == Progress::Writing
                {
                    asked.progress = Progress::Written(number);
                }
            }
            Err(_) => {
                state.asked.remove(id);
            }
        });
    }

    /// The commit of the branch to show after the present one, or before it.
    /// That is the first or the last one if none is shown yet.
    pub(super) fn step(&self, forward: bool) -> Result<Since, &'static str> {
        let state = self.state.borrow();
        let commits = match &state.snapshot {
            Some(Ok(snapshot)) if !snapshot.commits.is_empty() => &snapshot.commits,
            _ => return Err("This branch has no commits of its own"),
        };
        let shown = match (&state.next, &state.base) {
            (Some(Since::Only(id)), _) | (None, Base::Since(Since::Only(id))) => Some(id),
            _ => None,
        };
        let next = match commits.iter().position(|id| Some(id) == shown) {
            None if forward => commits.first(),
            None => commits.last(),
            Some(at) if forward => commits.get(at + 1),
            Some(at) => at.checked_sub(1).and_then(|at| commits.get(at)),
        };
        next.map(|id| Since::Only(*id)).ok_or(if forward {
            "This is the last commit of the branch"
        } else {
            "This is the first commit of the branch"
        })
    }

    /// What the files can be compared with.
    pub(super) fn offered(&self) -> Vec<ReviewBase> {
        self.state.borrow().model.bases.clone()
    }

    /// Compares the files with another text, and remembers that for the branch.
    /// The review stays as it is until the changes since then were read.
    pub(super) fn compare_with(&self, base: Base, marks: &Marks) {
        self.update(|state| {
            let mut choices: &[Choice] = &[];
            (state.next, state.awaited) = (None, None);
            if let Some(Ok(snapshot)) = &state.snapshot {
                marks.set_base(&snapshot.branch, base.id());
                choices = &snapshot.choices;
                if let Base::Since(since) = &base {
                    let read = state.comparison.as_ref().map(|(read, _)| read);
                    state.next = Some(since.clone()).filter(|since| read != Some(since));
                }
            }
            let chosen = beside(choices, &base);
            state.chosen = chosen.or_else(|| state.chosen.take());
            if state.next.is_none() {
                state.base = base;
            }
        });
    }

    /// Works what the user reviewed into the `difference` that was read. There is nothing
    /// as long as that has to be found out for some files.
    fn compare(
        self: &Rc<Self>,
        difference: &Difference,
        branch: &Branch,
        git: &Git,
    ) -> Option<Result<Comparison, String>> {
        let State {
            comparison,
            finding,
            ..
        } = &mut *self.state.borrow_mut();
        if finding.running.is_some() {
            return None;
        }
        if let Some(problem) = finding.problem.take() {
            return Some(Err(problem));
        }
        let shown = (comparison.as_ref()).and_then(|(_, shown)| shown.as_ref().ok());
        let known = |id: &str| (finding.found.get(id)).or_else(|| shown?.file(id));
        match Comparison::new(difference, branch, &git.marks, known) {
            Ok(comparison) => {
                finding.found.clear();
                Some(Ok(comparison))
            }
            Err(question) => {
                let review = Rc::downgrade(self);
                finding.running = Some(git.own.ask(question, move |answer, _| {
                    let Some(review) = review.upgrade() else {
                        return;
                    };
                    let finding = &mut review.state.borrow_mut().finding;
                    finding.running = None;
                    match answer {
                        // Those that were found before may be asked for by now.
                        Ok(found) => finding.found.extend(found.0),
                        Err(problem) => finding.problem = Some(problem),
                    }
                }));
                None
            }
        }
    }

    /// Shows what was `read` of the worktree, and the comparison with the older commit that
    /// was asked for.
    fn publish(
        &self,
        read: &Read,
        comparison: Option<(Since, Result<Comparison, String>)>,
        marks: &Marks,
    ) {
        self.update(|state| {
            state.shown = read.number;
            state.asked.retain(
                |_, asked| !matches!(asked.progress, Progress::Written(number) if number <= read.seen),
            );
            let compared = comparison.as_ref().map(|(since, _)| since);
            if let Some(next) = state.next.take_if(|next| compared == Some(&*next)) {
                state.base = Base::Since(next);
            }
            state.comparison = comparison;
            let mut snapshot = read.result.clone();
            if let Ok(snapshot) = &mut snapshot {
                snapshot.since = None;
                let had_merge =
                    matches!(&state.snapshot, Some(Ok(before)) if before.merge.is_some());
                if state.branch.as_ref() != Some(&snapshot.branch)
                    || had_merge != snapshot.merge.is_some()
                {
                    state.next = None;
                    if state.branch.is_none() && state.base != Base::Commit {
                        // The user chose it before anything was read.
                        marks.set_base(&snapshot.branch, state.base.id());
                    } else {
                        state.base = first_base(snapshot, marks);
                        state.chosen = beside(&snapshot.choices, &state.base);
                    }
                    state.branch = Some(snapshot.branch.clone());
                }
                state.entries.clone_from(&snapshot.entries);
                let unchanged =
                    |id: &str| (snapshot.commit.iter()).any(|f| f.id == id && f.changes.is_empty());
                state.done.take_if(|id| !unchanged(id));
            }
            state.snapshot = Some(snapshot);
            state.go_to_awaited();
            state.go_to_conflict();
        });
    }
}

impl ViewProvider for Review {
    fn is_review(&self) -> bool {
        true
    }

    fn shows_file(&self, path: &Path) -> bool {
        (self.state.borrow().model.files.iter())
            .any(|file| file.file == path && file.working.is_some() && file.problem.is_none())
    }

    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Review(Rc::clone(&self.state.borrow().model))
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let ViewEvent::Native(event) = event else {
            return Ok(());
        };
        if let Some(ShowFile(id, line)) = event.get() {
            self.show(id.clone(), *line);
            return Ok(());
        }
        if let Some(ShowConflict) = event.get() {
            self.update(|state| state.awaits_conflict = true);
            return Ok(());
        }
        let git = (cx.services.get::<Git>())
            .ok_or_else(|| CommandError::failed("Git is not available"))?;
        if let Some(ShowSince(base, file)) = event.get() {
            self.compare_with(base.clone(), &git.marks);
            self.update(|state| {
                state.awaited.clone_from(file);
                state.go_to_awaited();
            });
            return Ok(());
        }
        match event.get::<ReviewEvent>() {
            Some(event) => git.review_event(self, event, cx),
            None => Ok(()),
        }
    }
}

/// The open reviews.
#[derive(Default)]
pub(super) struct Reviews {
    open: RefCell<Vec<Weak<Review>>>,
}

impl Reviews {
    pub(super) fn list(&self) -> Vec<Rc<Review>> {
        let mut open = self.open.borrow_mut();
        open.retain(|review| review.strong_count() > 0);
        open.iter().filter_map(Weak::upgrade).collect()
    }
}

/// The ordinary document of the file at `path`, if it is open.
pub(super) fn open_document<'a>(shell: &'a Shell, path: &Path) -> Option<&'a Document> {
    shell.documents().iter().find(|document| {
        document.kind.as_str() == DOCUMENT_SOURCE && document.backing_file() == Some(path)
    })
}

/// What the tests leave out of the changes of `file`, in the order of the lines.
fn gaps(file: &ReviewFile, shell: &Shell) -> Vec<(usize, Gap)> {
    let Some(working) = &file.working else {
        return Vec::new();
    };
    let shown = shown_text(shell, &file.file).filter(|shown| shown != working);
    let edited = shown.as_ref().map(|shown| file.changes_to(shown));
    let text = shown.as_ref().unwrap_or(working);
    let changes = edited.as_deref().unwrap_or(&file.changes);
    let runs = file.measured_changes(text, changes).into_iter();
    let uncovered = runs
        .filter(|(_, ran)| !ran)
        .map(|(run, _)| (run.start, Gap::Uncovered));
    let tried = file.tried_changes(text, changes).into_iter().zip(changes);
    let unnoticed = tried
        .filter(|(tried, _)| tried.as_ref().is_some_and(TriedChange::is_unnoticed))
        .map(|(_, change)| (change.new.start, Gap::Unnoticed));
    let mut gaps: Vec<_> = uncovered.chain(unnoticed).collect();
    gaps.sort_by_key(|(line, _)| *line);
    gaps
}

/// The text of the file at `path` as its editor shows it, if it is open.
pub(super) fn shown_text(shell: &Shell, path: &Path) -> Text {
    let session = open_document(shell, path)?.provider.session()?;
    Some(session.text().to_string().into())
}

/// Whether there is no such file in the worktree.
fn is_gone(file: &ReviewFile) -> bool {
    file.change == FileChange::Deleted || file.working.is_none() && file.problem.is_none()
}

pub(super) fn target(
    review: &Review,
    file: &ReviewFile,
    staged: bool,
) -> Result<Target, CommandError> {
    let path = navigation::file_id_path(&file.id)
        .ok_or_else(|| CommandError::failed("The file is no longer listed"))?;
    let renamed_from = file.old_path.as_ref().filter(|_| staged);
    Ok(Target {
        root: review.root.clone(),
        path: path.into_owned().into(),
        staged,
        kind: Kind::Modified,
        renamed_from: renamed_from.map(|path| PathBuf::from(path).into()),
    })
}

impl Git {
    /// Registers the review, and puts what can be done in it into the Git menu.
    pub(super) fn contribute_review(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        cx.document_factory(DocumentKind::literal(KIND), self.clone())?;
        let id = CommandId::literal(REVIEW);
        let (git, available) = (self.clone(), self.clone());
        let command = CommandDefinition::new(id.clone(), "Review Changes", move |cx| {
            let clicked: Option<GutterClick> =
                (cx.args).and_then(|args| serde_json::from_value(args.clone()).ok());
            let (root, file) = (git.place_to_review(cx.shell, clicked))
                .ok_or_else(|| CommandError::failed(git.no_worktree()))?;
            let line = clicked.map(|click| click.line - 1);
            open_review(cx.shell, &root, file.as_deref(), line);
            Ok(())
        });
        cx.register_command(command.available_when(move |shell, _, _| {
            let place = available.place_to_review(shell, None);
            (place.map(drop)).ok_or_else(|| available.no_worktree().to_owned())
        }))?;
        for kind in [Kind::Added, Kind::Modified, Kind::Deleted] {
            let context = MenuContext::Gutter(mark_kind(kind));
            cx.context_menu_item(context, "review", "Review This Change", id.clone(), None, 0)?;
        }
        let git = MenuId::literal(MENU_GIT);
        for (menu, order) in [(git.clone(), 1), (MenuId::literal(MENU_START), 2)] {
            cx.menu_item(menu, "review", "Review Changes", id.clone(), None, order)?;
        }
        let menu = MenuId::literal(MENU_REVIEW);
        cx.submenu(menu.clone(), "Review", git, 100)?;
        for (order, command) in (0..).zip(ReviewCommand::ALL) {
            let (item, id) = (
                command.id().trim_start_matches("review."),
                CommandId::literal(command.id()),
            );
            let group = match command {
                ReviewCommand::NextChange
                | ReviewCommand::PreviousChange
                | ReviewCommand::NextFile
                | ReviewCommand::PreviousFile
                | ReviewCommand::OtherPlace => 0,
                ReviewCommand::RevertChange | ReviewCommand::StageChange => 100,
                ReviewCommand::ToggleFile
                | ReviewCommand::ToggleSides
                | ReviewCommand::ToggleUnchanged
                | ReviewCommand::ToggleWhitespace
                | ReviewCommand::ToggleReviewed
                | ReviewCommand::HideUses => 200,
            };
            let order = group + order;
            cx.menu_item(menu.clone(), item, command.title(), id, None, order)?;
        }
        cx.key_binding("ctrl-alt-e", id.clone(), None)?;
        cx.command_keywords(&id, &["diff", "compare"])?;
        cx.toolbar_item(
            "review",
            "Review Changes",
            Some("git-compare"),
            id,
            None,
            400,
        )?;
        cx.toolbar_group("review", "Review", 30, true)?;
        cx.toolbar_item_in("review", "review")
    }

    /// The review of the worktree at `root`, if it is open.
    pub(super) fn review_of(&self, root: &Path) -> Option<Rc<Review>> {
        (self.reviews.list().into_iter()).find(|review| review.root == root)
    }

    /// The worktree to review and the file to go to: the one that was clicked
    /// or is in front, or the worktree chosen in Changes.
    pub(super) fn place_to_review(
        &self,
        shell: &Shell,
        clicked: Option<GutterClick>,
    ) -> Option<(PathBuf, Option<PathBuf>)> {
        let document = match clicked {
            Some(click) => shell.document(click.document),
            None => shell.active_document(),
        };
        let file = document.and_then(Document::backing_file);
        match file.and_then(|path| self.place_in_worktree(path)) {
            Some((root, file)) => Some((root, Some(file))),
            None => Some((self.commit_root()?, None)),
        }
    }

    /// The worktree that has the file or folder at `path`, and the path in it. One
    /// without an open project is known as long as its review is open.
    pub(super) fn place_in_worktree(&self, path: &Path) -> Option<(PathBuf, PathBuf)> {
        let (repos, reviews) = (self.repositories.borrow(), self.reviews.list());
        let roots = (repos.worktrees.keys()).chain(reviews.iter().map(|review| &review.root));
        let root = roots
            .filter(|root| path.starts_with(root))
            .max_by_key(|root| root.components().count())?;
        Some((root.clone(), path.strip_prefix(root).ok()?.to_owned()))
    }

    /// The review whose document is in front.
    pub(super) fn front_review(&self, shell: &Shell) -> Option<Rc<Review>> {
        let front = (shell.front_document()).filter(|front| front.kind.as_str() == KIND)?;
        self.review_of(Path::new(&front.resource))
    }

    /// Whether the tests of the files in the review in front were measured.
    /// `None` without a review.
    pub(crate) fn front_review_is_measured(&self, shell: &Shell) -> Option<bool> {
        Some(self.front_review(shell)?.is_measured())
    }

    /// Goes to the next gap of this kind, or of any, in the review in front, or to
    /// the one before. `None` without a review.
    pub(crate) fn go_to_gap(
        &self,
        shell: &mut Shell,
        forward: bool,
        kind: Option<Gap>,
    ) -> Option<Result<(), String>> {
        Some(self.front_review(shell)?.go_to_gap(shell, forward, kind))
    }

    /// Goes to `file` when the review of its worktree is in front.
    pub(super) fn show_in_front_review(&self, shell: &Shell, root: &Path, file: &Path) {
        if let Some(review) = self.front_review(shell)
            && review.root == root
        {
            review.show(navigation::file_id(file), None);
        }
    }

    /// The worktree and relative path of `file` if the review in front marks
    /// what was reviewed of it.
    pub(super) fn reviewed_file(&self, shell: &Shell, file: &Path) -> Option<(PathBuf, PathBuf)> {
        let review = self.front_review(shell)?;
        let path = file.strip_prefix(&review.root).ok()?;
        let id = navigation::file_id(path);
        (review.marked()?.files.iter().any(|file| file.id == id))
            .then(|| (review.root.clone(), path.to_owned()))
    }

    /// Marks all changes of a file as reviewed, or takes the marks if it was
    /// reviewed as a whole.
    pub(super) fn toggle_reviewed(&self, root: &Path, file: &Path, cx: &mut CommandContext<'_>) {
        let review = self.review_of(root).filter(|review| !review.stages());
        let Some((review, file)) = review.and_then(|review| {
            let file = review.file(&navigation::file_id(file))?;
            Some((review, file))
        }) else {
            return;
        };
        let reviewed = review.reviewed(&file) != Staged::Yes;
        self.mark(&review, &file, None, reviewed, cx);
    }

    /// Takes note that changes of a worktree were committed, staged or
    /// discarded from outside of its reviews, which ends the work on the file
    /// that the user is in.
    pub(super) fn end_review_of_file(&self, root: &Path, shell: &Shell) {
        let file = shell.active_document().and_then(Document::backing_file);
        let Some(file) = file.and_then(|file| file.strip_prefix(root).ok()) else {
            return;
        };
        let reviews = self.reviews.list();
        for review in reviews.iter().filter(|review| review.root == root) {
            review.state.borrow_mut().done = Some(navigation::file_id(file));
        }
    }

    /// What has to be read for each open review.
    pub(super) fn wanted_reviews(&self, cx: &CommandContext<'_>) -> BTreeMap<PathBuf, Wanted> {
        let reviews = self.reviews.list();
        if reviews.is_empty() {
            return BTreeMap::new();
        }
        let style = (cx.services.get::<DefaultStyle>()).map(|style| style.get());
        let whitespace = if self.ignores_whitespace.get() {
            Whitespace::Ignored
        } else {
            Whitespace::Compared
        };
        let wanted = |review: Rc<Review>| {
            let (mut keep, unsaved) = review.files_in_use(cx.shell);
            let mut state = review.state.borrow_mut();
            keep.extend((state.uses.iter()).flat_map(Uses::paths).cloned());
            let style = style.clone().unwrap_or_else(|| state.style.clone());
            let coverage = self.workspace.coverage_in(&review.root);
            let project = self.workspace.project_near(&review.root);
            let reordered = state.order.follow(project.as_ref());
            if reordered
                || state.unsaved != unsaved
                || state.style != style
                || state.coverage != coverage
                || state.whitespace != whitespace
            {
                (state.unsaved, state.style, state.coverage) = (unsaved, style, coverage);
                state.whitespace = whitespace;
                state.refresh();
            }
            let wanted = Wanted {
                keep,
                chosen: state.chosen.clone(),
                since: match (&state.next, &state.base) {
                    (Some(since), _) | (None, Base::Since(since)) => Some(since.clone()),
                    (None, Base::Commit | Base::Index) => None,
                },
                whitespace,
            };
            (review.root.clone(), wanted)
        };
        reviews.into_iter().map(wanted).collect()
    }

    /// Shows what was read last of each worktree under review. What was read before the
    /// last write to an index does not count, as another reading follows then.
    pub(super) fn show_reviews(&self) {
        let watching = self.watching.borrow();
        for review in self.reviews.list() {
            if let Some(read) = watching.read(&review.root)
                && read.seen >= self.written.get()
                && review.state.borrow().shown != read.number
            {
                self.show_review(&review, read);
            }
        }
    }

    /// Shows what was `read`, once it is known what the user reviewed of that.
    fn show_review(&self, review: &Rc<Review>, read: &Read) {
        let mut comparison = None;
        if let Ok(snapshot) = &read.result {
            if !self.know_marks(&review.root, &snapshot.branch) {
                return;
            }
            if let Some((since, difference)) = &snapshot.since {
                let compared = match difference {
                    Ok(difference) => review.compare(difference, &snapshot.branch, self),
                    Err(reason) => Some(Err(reason.clone())),
                };
                let Some(compared) = compared else {
                    return;
                };
                comparison = Some((since.clone(), compared));
            }
        }
        review.publish(read, comparison, &self.marks);
    }

    fn review_event(
        &self,
        review: &Review,
        event: &ReviewEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let listed = |id: &str| {
            (review.file(id)).ok_or_else(|| CommandError::failed("The file is no longer listed"))
        };
        match event {
            ReviewEvent::Open(files) => {
                let host = cx.shell.documents().iter().find(|document| {
                    document.kind.as_str() == KIND && Path::new(&document.resource) == review.root
                });
                let Some(host) = host.map(|host| host.id) else {
                    return Ok(());
                };
                for file in files.iter().filter_map(|id| review.file(id)) {
                    if !is_gone(&file) {
                        let kind = DocumentKind::literal(DOCUMENT_SOURCE);
                        cx.shell.hold_document(host, kind, file.file.clone());
                    }
                }
                Ok(())
            }
            ReviewEvent::Compare(id) if id == CHOOSE => {
                self.choose_base(&review.root, cx.shell);
                Ok(())
            }
            ReviewEvent::Compare(id) => {
                if let Some(base) = Base::from_id(id) {
                    review.compare_with(base, &self.marks);
                }
                Ok(())
            }
            ReviewEvent::ShowReviewed(shown) => {
                review.update(|state| state.hides_reviewed = !shown);
                Ok(())
            }
            ReviewEvent::ShowWhitespace(whitespace) => {
                let settings = (cx.services.get::<Settings>())
                    .ok_or_else(|| CommandError::failed("The settings are not available"))?;
                let is_ignored = *whitespace == Whitespace::Ignored;
                (settings.set_user(self.ignores_whitespace.key(), &is_ignored, cx.shell))
                    .map_err(CommandError::failed)
            }
            ReviewEvent::ShowUses(uses) => {
                review.show_uses(uses, cx.shell);
                Ok(())
            }
            ReviewEvent::HideUses => {
                review.hide_uses(cx.shell);
                Ok(())
            }
            ReviewEvent::Check { file, lines } => {
                let (file, lines) = (listed(file)?, lines.as_deref());
                if file.merged.is_some() {
                    return self.resolve(review, &file, cx);
                }
                if review.stages() {
                    return self.stage(review, &file, lines, cx);
                }
                self.mark(review, &file, lines, true, cx);
                Ok(())
            }
            ReviewEvent::Uncheck { file, lines } => {
                let (file, lines) = (listed(file)?, lines.as_deref());
                if review.stages() {
                    self.unstage(review, &file, lines, cx);
                } else {
                    self.mark(review, &file, lines, false, cx);
                }
                Ok(())
            }
            ReviewEvent::Discard(file) => self.discard_file(review, &*listed(file)?, cx),
            ReviewEvent::Settle { file, theirs } => self.settle(review, &*listed(file)?, *theirs),
            ReviewEvent::OpenTab(file) => {
                let file = listed(file)?;
                if is_gone(&file) {
                    return Err(CommandError::failed("The file is gone from disk"));
                }
                open_working_file(cx.shell, &file.file)
            }
        }
    }

    /// Marks changes of a file as reviewed, as the editor shows them, or takes
    /// their marks.
    fn mark(
        &self,
        review: &Review,
        file: &ReviewFile,
        lines: Option<&[Range<usize>]>,
        reviewed: bool,
        cx: &mut CommandContext<'_>,
    ) {
        let shown = shown_text(cx.shell, &file.file);
        if reviewed {
            // The marks are right without this, but the review tells what is
            // reviewed from the text on disk.
            let _ = save_exactly(&file.file, cx);
        }
        review.update(|state| {
            let Some(comparison) = state.comparison() else {
                return;
            };
            let branch = comparison.branch.clone();
            let Some(compared) = comparison.file_mut(&file.id) else {
                return;
            };
            let mark = if reviewed {
                if let Some(text) = shown {
                    compared.expect(text);
                }
                let mark = compared.check(lines);
                if mark.is_none() {
                    return;
                }
                mark
            } else {
                compared.uncheck(lines)
            };
            self.marks.set(&branch, &file.id, mark);
            comparison.follow(&self.marks);
            state.finding.found.remove(&file.id);
        });
    }

    /// Tells Git that a file which it could not merge is to be as the editor shows
    /// it, once nothing is left to decide there.
    pub(super) fn resolve(
        &self,
        review: &Review,
        file: &ReviewFile,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let text = shown_text(cx.shell, &file.file).or_else(|| file.working.clone());
        let base = file.base.as_deref().unwrap_or_default();
        let merged = compare_merged(base, None, text.as_deref().unwrap_or_default());
        match conflicts_first(merged.conflicts.len(), &file.path) {
            None => self.stage(review, file, None, cx),
            Some(reason) => Err(CommandError::failed(reason)),
        }
    }

    /// Stages changes of a file as the editor shows them. Unsaved edits are
    /// saved first, exactly as they are, so that the disk is not behind.
    fn stage(
        &self,
        review: &Review,
        file: &ReviewFile,
        lines: Option<&[Range<usize>]>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let shown = shown_text(cx.shell, &file.file);
        let saved = !save_exactly(&file.file, cx)?;
        let working = shown.or_else(|| file.working.clone());
        let (Some(lines), Some(text)) = (lines, &working) else {
            let write = match &working {
                Some(text) if !saved => Write::Text(Arc::clone(text)),
                _ => Write::Add,
            };
            review.ask(&file.id, working, Staged::Yes, write);
            self.write_next(cx);
            return Ok(());
        };
        let staged = file.checked.as_deref().unwrap_or_default();
        let Some(next) = take_changes(file.whitespace, staged, text, lines) else {
            return Ok(());
        };
        let next: Arc<str> = next.into();
        let (in_index, write) = if next == *text && saved {
            (Staged::Yes, Write::Add)
        } else {
            (Staged::Partly, Write::Text(Arc::clone(&next)))
        };
        review.ask(&file.id, Some(next), in_index, write);
        self.write_next(cx);
        Ok(())
    }

    /// Takes changes of a file out of the next commit. The file on disk and in
    /// the editor stays as it is. One that a merge was waiting for waits again.
    fn unstage(
        &self,
        review: &Review,
        file: &ReviewFile,
        lines: Option<&[Range<usize>]>,
        cx: &mut CommandContext<'_>,
    ) {
        if file.merged.is_some() {
            review.ask(&file.id, None, Staged::No, Write::Unresolve);
            return self.write_next(cx);
        }
        let committed = review.committed(&file.id);
        let next = match (lines, &committed, &file.checked) {
            (Some(lines), Some(committed), Some(staged)) => {
                match take_changes(file.whitespace, staged, committed, lines) {
                    Some(next) if next != **committed => Some(Arc::<str>::from(next)),
                    Some(_) => None,
                    None => return,
                }
            }
            _ => None,
        };
        match next {
            Some(next) => {
                let write = Write::Text(Arc::clone(&next));
                review.ask(&file.id, Some(next), Staged::Partly, write);
            }
            None => review.ask(&file.id, committed, Staged::No, Write::Reset),
        }
        self.write_next(cx);
    }

    /// Starts the next write to an index that a review or a checkbox in
    /// Changes asked for, unless Git is busy. The end of every Git action
    /// comes back here. A commit that waits for the writes is made after them.
    pub(super) fn write_next(&self, cx: &mut CommandContext<'_>) {
        if self.actions.busy.get() {
            return;
        }
        let next = (self.reviews.list().into_iter())
            .find_map(|review| Some((review.next_write()?, review)));
        let Some(((id, write, expected), review)) = next else {
            self.write_wishes(cx);
            self.commit_next(cx);
            return;
        };
        let target = review
            .file(&id)
            .ok_or_else(|| CommandError::failed("The file is no longer listed"))
            .and_then(|file| target(&review, &file, write == Write::Reset));
        let (root, file) = (review.root.clone(), id.clone());
        let started = target.and_then(|target| {
            let write = WriteIndex {
                paths: target.paths(),
                root: target.root,
                write,
                expected,
            };
            self.write(write, move |git, result, cx| {
                git.finish_write(&root, &file, result, cx);
            })
        });
        if let Err(error) = started {
            self.finish_write(&review.root, &id, Err(error.to_string()), cx);
        }
    }

    fn finish_write(
        &self,
        root: &Path,
        id: &str,
        result: Result<Option<String>, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let number = self.count_write();
        if let Err(error) = &result {
            cx.shell.report_failure(error);
        }
        for review in self.reviews.list() {
            if review.root == root {
                review.finish_write(id, number, result.clone());
            }
        }
        self.refresh_after_write(cx);
    }

    /// Undoes every change of a file. In a text this is one edit that the
    /// editor can undo again. Anything that loses work asks first.
    fn discard_file(
        &self,
        review: &Review,
        file: &ReviewFile,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let base = review.state.borrow().base.clone();
        let staged = base == Base::Commit && file.state != Staged::No;
        let mut target = target(review, file, false)?;
        target.kind = kind_of(file.change);
        let document = open_document(cx.shell, &file.file);
        let session = document.and_then(|document| document.provider.session());
        // The editor cannot bring back a staged version that differs from its text.
        let session = session.filter(|_| !staged || file.state != Staged::Partly);
        let (Kind::Modified, Some(session), Some(text)) = (target.kind, session, &file.base) else {
            return match base {
                Base::Commit | Base::Index => self.discard(target, staged, cx),
                Base::Since(_) => Err(CommandError::failed(
                    "Only changes in an open text can be undone from here",
                )),
            };
        };
        if let Some(reason) =
            (cx.shell).file_reservation_reason(&session.path(), session.file_identity())
        {
            return Err(CommandError::failed(reason));
        }
        session
            .replace(session.revision(), ropey::Rope::from_str(text), None)
            .map_err(CommandError::failed)?;
        save_exactly(&file.file, cx)?;
        if staged {
            self.unstage(review, file, None, cx);
        }
        cx.shell.set_status(format!(
            "Discarded the changes in {}. Undo in its editor brings them back.",
            file.path
        ));
        Ok(())
    }
}

/// Starts to save unsaved edits of the file at `path` without formatting them.
/// Returns whether there are any.
pub(super) fn save_exactly(path: &Path, cx: &mut CommandContext<'_>) -> Result<bool, CommandError> {
    let Some(document) = open_document(cx.shell, path) else {
        return Ok(false);
    };
    let (id, provider) = (document.id, document.provider.clone());
    if !(provider.session()).is_some_and(|session| session.status().dirty) {
        return Ok(false);
    }
    let save = SourceEvent::SaveForLaunch {
        document: id,
        through: Vec::new(),
    };
    provider.handle(save.into(), cx)?;
    Ok(true)
}

/// The same change as the rows of Changes tell it.
pub(super) fn kind_of(change: FileChange) -> Kind {
    match change {
        FileChange::Added => Kind::Added,
        FileChange::Deleted => Kind::Deleted,
        // It may have unsaved edits.
        FileChange::Modified | FileChange::Unchanged => Kind::Modified,
        FileChange::Conflicted => Kind::Conflicted,
        FileChange::Renamed => Kind::Renamed,
    }
}

/// The kind of the marks beside changed lines of a source.
pub(super) fn mark_kind(change: Kind) -> String {
    format!("git.{}", change.label().to_ascii_lowercase())
}

/// Opens the review of the worktree at `root` and goes to `file` in it: to a
/// zero-based `line` of its working text, or to its first change.
pub(super) fn open_review(
    shell: &mut Shell,
    root: &Path,
    file: Option<&Path>,
    line: Option<usize>,
) {
    let (kind, root) = (DocumentKind::literal(KIND), root.to_string_lossy());
    match file {
        Some(file) => shell.open_document_with_event(
            kind,
            root,
            ViewEvent::Native(NativeValue::new(ShowFile(navigation::file_id(file), line))),
        ),
        None => shell.open_document(kind, root),
    }
}

/// Opens the review of the worktree at `root`, and goes to the first conflict that an
/// operation left there which just ended.
pub(super) fn open_at_conflict(shell: &mut Shell, root: &Path) {
    let event = ViewEvent::Native(NativeValue::new(ShowConflict));
    shell.open_document_with_event(DocumentKind::literal(KIND), root.to_string_lossy(), event);
}

/// Opens the review of the worktree at `root` to compare the files with `base`.
/// Goes to a zero-based line of a file in it, or to the first change of the file,
/// if that has any.
pub(super) fn open_with_base(
    shell: &mut Shell,
    root: &Path,
    base: Base,
    place: Option<(PathBuf, Option<usize>)>,
) {
    let file = place.map(|(file, line)| ShowFile(navigation::file_id(&file), line));
    shell.open_document_with_event(
        DocumentKind::literal(KIND),
        root.to_string_lossy(),
        ViewEvent::Native(NativeValue::new(ShowSince(base, file))),
    );
}

impl DocumentFactory for Git {
    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let root = request.resource;
        let path = PathBuf::from(root);
        if !path.is_absolute() {
            return Err(CommandError::failed(format!(
                "Cannot review {root}: it is not a folder"
            )));
        }
        let name = path.file_name().unwrap_or(path.as_os_str());
        let title = format!("Review: {}", name.to_string_lossy());
        let review = Rc::new(Review {
            root: path,
            state: RefCell::default(),
        });
        review.update(|_| ());
        self.reviews.open.borrow_mut().push(Rc::downgrade(&review));
        Ok(OpenedDocument {
            title,
            provider: review,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use retrowork_platform::{
        Platform, TextPoint, ViewTarget,
        document_session::DocumentSession,
        review::{FileLine, ReviewFile, ReviewUse},
    };

    use super::{
        super::tests::{await_git, changes_rows, platform, question, select_file, send},
        *,
    };
    use crate::git::{
        mutation::{RESOLVED, STALE},
        repository::tests::{git, init, stopped_git},
    };

    /// An open review of a repository.
    struct Fixture {
        platform: Platform,
        root: PathBuf,
        review: DocumentId,
        _directory: tempfile::TempDir,
    }

    impl Fixture {
        /// Commits `files`, calls `change` with the worktree, and opens its
        /// review.
        fn new(files: &[(&str, &str)], change: impl FnOnce(&Path)) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            init(&root);
            for (name, text) in files {
                fs::write(root.join(name), text).unwrap();
            }
            git(&root, &["add", "."]);
            git(&root, &["commit", "-m", "Base"]);
            change(&root);
            let mut platform = Platform::builder()
                .module(retrowork_editor::EditorModule)
                .module(ProjectsModule::default())
                .user_settings(root.join(".git/settings.toml"))
                .build();
            open_review(platform.shell_mut(), &root, None, None);
            platform.flush_requests().unwrap();
            let review = platform.shell().active_document().unwrap().id;
            let mut fixture = Self {
                platform,
                root,
                review,
                _directory: directory,
            };
            fixture.wait(|model| !model.files.is_empty());
            fixture
        }

        fn wait(&mut self, ready: impl Fn(&ReviewModel) -> bool) {
            let review = self.review;
            await_git(&mut self.platform, |platform| {
                match platform.document_content(review) {
                    Some(ViewContent::Review(model)) => ready(&model),
                    _ => panic!("expected a review"),
                }
            });
        }

        fn model(&self) -> Rc<ReviewModel> {
            match self.platform.document_content(self.review) {
                Some(ViewContent::Review(model)) => model,
                _ => panic!("expected a review"),
            }
        }

        fn file(&self, path: &str) -> Arc<ReviewFile> {
            let model = self.model();
            let file = model.files.iter().find(|file| file.path == path);
            Arc::clone(file.unwrap_or_else(|| panic!("{path} is not listed")))
        }

        fn try_send(&mut self, event: ReviewEvent) -> Result<(), CommandError> {
            self.platform
                .view_event(&ViewTarget::Document(self.review), event.into())
        }

        fn send(&mut self, event: ReviewEvent) {
            self.try_send(event).unwrap();
        }

        /// Opens the file `path` as a part of the review and works in it.
        fn enter(&mut self, path: &str) -> DocumentSession {
            let file = self.file(path);
            self.send(ReviewEvent::Open(vec![file.id.clone()]));
            let session = |platform: &Platform| {
                let document = open_document(platform.shell(), &file.file)?;
                Some((document.id, document.provider.session()?))
            };
            await_git(&mut self.platform, |platform| session(platform).is_some());
            let (document, session) = session(&self.platform).unwrap();
            (self.platform).focus_held_document(self.review, Some(document));
            session
        }

        /// Waits until every asked write is done and read again.
        fn settle(&mut self) {
            let git = self.platform.services().get::<Git>().unwrap();
            await_git(&mut self.platform, |_| {
                let reviews = git.reviews.list();
                (reviews.iter()).all(|review| review.state.borrow().asked.is_empty())
            });
        }

        /// The text of `path` in the index.
        fn staged(&self, path: &str) -> String {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.root)
                .args(["show", &format!(":{path}")])
                .output()
                .unwrap();
            assert!(output.status.success(), "{path} is not in the index");
            String::from_utf8(output.stdout).unwrap()
        }

        /// Waits until the file on disk has `text` and the editor knows that it
        /// is saved. Saving ends on its own.
        fn wait_until_saved(&mut self, path: &str, text: &str) {
            let file = self.root.join(path);
            await_git(&mut self.platform, |platform| {
                let session = open_document(platform.shell(), &file)
                    .and_then(|document| document.provider.session());
                session.is_none_or(|session| !session.status().dirty)
                    && fs::read_to_string(&file).unwrap() == text
            });
        }

        fn saved(&self, path: &str) -> String {
            fs::read_to_string(self.root.join(path)).unwrap()
        }
    }

    #[test]
    fn a_review_lists_the_changed_files_with_their_texts() {
        let mut review = Fixture::new(
            &[
                ("changed.txt", "old\n"),
                ("staged.txt", "old\n"),
                ("both.txt", "old\n"),
                ("gone.txt", "old\n"),
                ("from.txt", "one\ntwo\nthree\n"),
                ("same.txt", "old\n"),
            ],
            |root| {
                fs::write(root.join("staged.txt"), "new\n").unwrap();
                fs::write(root.join("both.txt"), "next\n").unwrap();
                git(root, &["add", "staged.txt", "both.txt"]);
                git(root, &["mv", "from.txt", "to.txt"]);
                fs::write(root.join("both.txt"), "new\n").unwrap();
                fs::write(root.join("changed.txt"), "new\n").unwrap();
                fs::remove_file(root.join("gone.txt")).unwrap();
                fs::write(root.join("fresh.txt"), "new\n").unwrap();
                fs::write(root.join("image.png"), [0, 1, 2]).unwrap();
                std::os::unix::fs::symlink("same.txt", root.join("link")).unwrap();
            },
        );
        review.wait(|model| model.files.len() == 8);
        let model = review.model();
        let listed = |model: &ReviewModel| {
            (model.files.iter())
                .map(|file| (file.path.clone(), file.change, file.state))
                .collect::<Vec<_>>()
        };
        let row = |path: &str, change, staged| (path.to_owned(), change, staged);
        assert_eq!(
            listed(&model),
            [
                row("both.txt", FileChange::Modified, Staged::Partly),
                row("changed.txt", FileChange::Modified, Staged::No),
                row("fresh.txt", FileChange::Added, Staged::No),
                row("gone.txt", FileChange::Deleted, Staged::No),
                row("image.png", FileChange::Added, Staged::No),
                row("link", FileChange::Added, Staged::No),
                row("staged.txt", FileChange::Modified, Staged::Yes),
                row("to.txt", FileChange::Renamed, Staged::Yes),
            ]
        );
        let both = review.file("both.txt");
        assert_eq!(both.base.as_deref(), Some("old\n"));
        assert_eq!(both.checked.as_deref(), Some("next\n"));
        assert_eq!(both.working.as_deref(), Some("new\n"));
        assert_eq!(both.changes.len(), 1);
        assert_eq!(review.file("to.txt").old_path.as_deref(), Some("from.txt"));
        assert_eq!(review.file("gone.txt").working, None);
        assert_eq!(review.file("fresh.txt").base, None);
        let problem = |path| review.file(path).problem.clone().unwrap();
        assert_eq!(problem("image.png"), "Binary file");
        assert!(problem("link").starts_with("Not a regular file"));

        // The other base compares the same files with the index.
        review.send(ReviewEvent::Compare("index".into()));
        let model = review.model();
        assert_eq!(model.bases[model.base].label, "Staged");
        assert_eq!(review.file("both.txt").base.as_deref(), Some("next\n"));
        assert!(model.files.iter().all(|file| file.path != "staged.txt"));

        // A file that is only in the other list brings its base with it.
        let git = review.platform.services().get::<Git>().unwrap();
        git.show_in_front_review(review.platform.shell(), &review.root, "staged.txt".as_ref());
        let model = review.model();
        assert_eq!(model.base, 0);
        assert_eq!(
            model.reveal.as_ref().unwrap().file,
            review.file("staged.txt").id
        );
    }

    #[test]
    fn one_change_goes_into_the_next_commit_and_out_again() {
        let old: String = (1..=20).map(|line| format!("{line}\n")).collect();
        let new = old.replace("2\n3\n", "2\nthree\n");
        let mut review = Fixture::new(&[("list.txt", &old)], |root| {
            fs::write(root.join("list.txt"), &new).unwrap();
        });
        let file = review.file("list.txt").id.clone();
        let stage = |lines: Option<_>| ReviewEvent::Check {
            file: file.clone(),
            lines: lines.map(|lines| vec![lines]),
        };

        // The unsaved edit is a second change. Staging it saves it first.
        let session = review.enter("list.txt");
        let edited = new.replace("18\n", "eighteen\n");
        session.edit(edited.as_str().into());
        review.send(stage(Some(17..18)));
        let shown = review.file("list.txt");
        assert_eq!(shown.state, Staged::Partly, "shown before it is done");
        let only_second = old.replace("18\n", "eighteen\n");
        review.settle();
        assert_eq!(review.staged("list.txt"), only_second);
        review.wait_until_saved("list.txt", &edited);

        // The other one goes in as well, and both come out at once.
        review.send(stage(Some(2..3)));
        await_git(&mut review.platform, |_| true);
        review.wait(|model| model.files[0].state == Staged::Yes);
        let unstage = |lines| ReviewEvent::Uncheck {
            file: file.clone(),
            lines,
        };
        review.send(unstage(Some(vec![2..3, 17..18])));
        assert_eq!(review.file("list.txt").state, Staged::No);
        review.settle();
        assert_eq!(review.staged("list.txt"), old);
        assert_eq!(review.saved("list.txt"), edited);

        // The whole file.
        review.send(stage(None));
        review.settle();
        assert_eq!(review.staged("list.txt"), edited);
        review.send(unstage(None));
        review.settle();
        assert_eq!(review.staged("list.txt"), old);
        assert_eq!(review.file("list.txt").state, Staged::No);
    }

    #[test]
    fn a_change_is_staged_without_the_white_space_around_it() {
        let old = "a {\n  b\n  c\n}\n";
        let new = "a {\n    b\n    new\n    c\n}\n";
        let mut review = Fixture::new(&[("list.txt", old), ("blank.txt", "x\n")], |root| {
            fs::write(root.join("list.txt"), new).unwrap();
            fs::write(root.join("blank.txt"), " x\n").unwrap();
        });
        let count = |review: &Fixture, path: &str| review.file(path).changes.len();
        assert_eq!(count(&review, "blank.txt"), 1);
        review.send(ReviewEvent::ShowWhitespace(Whitespace::Ignored));
        let is_left_out = |file: &Arc<ReviewFile>| file.whitespace == Whitespace::Ignored;
        review.wait(|model| model.files.iter().all(is_left_out));
        assert_eq!(count(&review, "blank.txt"), 0);

        // It goes into the next commit alone, and out again.
        let file = review.file("list.txt").id.clone();
        let (added, place) = (2..3, 2..2);
        review.send(ReviewEvent::Check {
            file: file.clone(),
            lines: Some(vec![added]),
        });
        review.settle();
        let without = "a {\n  b\n    new\n  c\n}\n";
        assert_eq!(review.staged("list.txt"), without);
        let lines = Some(vec![place]);
        review.send(ReviewEvent::Uncheck { file, lines });
        review.settle();
        assert_eq!(review.staged("list.txt"), old);

        // The next start knows the choice.
        let settings = fs::read_to_string(review.root.join(".git/settings.toml")).unwrap();
        assert!(
            settings.contains("\nignore-white-space = true"),
            "{settings}"
        );
    }

    #[test]
    fn a_failed_write_shows_what_is_staged_really() {
        let mut review = Fixture::new(&[("note.txt", "old\n")], |root| {
            fs::write(root.join("note.txt"), "new\n").unwrap();
            fs::write(root.join(".git/index.lock"), "").unwrap();
        });
        let file = review.file("note.txt").id.clone();
        review.send(ReviewEvent::Check { file, lines: None });
        assert_eq!(review.file("note.txt").state, Staged::Yes);
        review.wait(|model| model.files[0].state == Staged::No);
        let shell = review.platform.shell();
        assert!(shell.status().contains("index.lock"), "{}", shell.status());
    }

    #[test]
    fn discarded_changes_come_back_with_undo_in_the_editor() {
        let mut review = Fixture::new(&[("note.txt", "old\n")], |root| {
            fs::write(root.join("note.txt"), "new\n").unwrap();
            git(root, &["add", "note.txt"]);
        });
        let session = review.enter("note.txt");
        let file = review.file("note.txt").id.clone();
        review.send(ReviewEvent::Discard(file));
        assert_eq!(session.text(), "old\n");
        assert_eq!(session.replacements(), 1, "one step for undo");
        review.wait_until_saved("note.txt", "old\n");
        review.settle();
        assert_eq!(review.staged("note.txt"), "old\n");
        // The file stays while the user is in it, so that undo is at hand.
        review.wait(|model| model.files.len() == 1 && model.files[0].changes.is_empty());
        (review.platform).focus_held_document(review.review, None);
        review.wait(|model| model.files.is_empty());
        assert!(review.model().empty_hint.starts_with("There is nothing"));
    }

    #[test]
    fn a_new_file_is_deleted_after_a_question_and_a_deleted_one_comes_back() {
        let mut review = Fixture::new(&[("gone.txt", "old\n"), ("from.txt", "text\n")], |root| {
            fs::remove_file(root.join("gone.txt")).unwrap();
            fs::write(root.join("fresh.txt"), "new\n").unwrap();
            git(root, &["mv", "from.txt", "to.txt"]);
        });
        let id = |review: &Fixture, path| review.file(path).id.clone();
        let gone = id(&review, "gone.txt");
        review.send(ReviewEvent::Discard(gone));
        review.wait(|model| model.files.len() == 2);
        assert_eq!(review.saved("gone.txt"), "old\n");

        let fresh = id(&review, "fresh.txt");
        review.send(ReviewEvent::Discard(fresh));
        let asked = question(&mut review.platform);
        review.platform.answer_confirmation(&asked, true);
        review.wait(|model| model.files.len() == 1);
        assert!(!review.root.join("fresh.txt").exists());

        let renamed = id(&review, "to.txt");
        let refusal = review.try_send(ReviewEvent::Discard(renamed));
        assert!(refusal.unwrap_err().to_string().contains("rename"));
    }

    #[test]
    fn a_staged_version_that_the_editor_does_not_have_is_lost_only_after_a_question() {
        let mut review = Fixture::new(&[("note.txt", "old\n")], |root| {
            fs::write(root.join("note.txt"), "staged\n").unwrap();
            git(root, &["add", "note.txt"]);
            fs::write(root.join("note.txt"), "new\n").unwrap();
        });
        review.enter("note.txt");
        let file = review.file("note.txt").id.clone();
        review.send(ReviewEvent::Discard(file));
        let asked = question(&mut review.platform);
        let detail = &asked.question().detail;
        assert!(detail.contains("What is staged of it"), "{detail}");
        assert_eq!(review.staged("note.txt"), "staged\n");
        assert_eq!(review.saved("note.txt"), "new\n");
        review.platform.answer_confirmation(&asked, true);
        review.wait_until_saved("note.txt", "old\n");
        await_git(&mut review.platform, |platform| {
            platform.shell().status() == "Discarded file changes"
        });
        assert_eq!(review.staged("note.txt"), "old\n");
    }

    #[test]
    fn an_edit_during_the_question_about_a_conflict_is_kept() {
        let mut review = Fixture::new(&[("image.bin", "\0base")], |root| {
            git(root, &["switch", "-c", "topic"]);
            git(root, &["rm", "image.bin"]);
            git(root, &["commit", "-m", "Theirs"]);
            git(root, &["switch", "main"]);
            fs::write(root.join("image.bin"), "\0ours").unwrap();
            git(root, &["commit", "-a", "-m", "Ours"]);
            stopped_git(root, &["merge", "topic"]);
            fs::write(root.join("image.bin"), b"\0edited\xff").unwrap();
        });
        let path = review.root.join("image.bin");
        let index = |review: &Fixture| {
            let args = ["ls-files", "--stage", "image.bin"];
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&review.root)
                .output();
            String::from_utf8(output.unwrap().stdout).unwrap()
        };
        let take_theirs = |review: &mut Fixture| {
            let file = review.file("image.bin").id.clone();
            review.send(ReviewEvent::Settle { file, theirs: true });
            question(&mut review.platform)
        };
        let status = |review: &mut Fixture, text: &str| {
            await_git(&mut review.platform, |platform| {
                platform.shell().status().contains(text)
            });
        };
        let both = index(&review);
        assert_eq!(both.lines().count(), 2, "{both}");

        let asked = take_theirs(&mut review);
        assert!(asked.question().detail.starts_with("Delete image.bin?"));
        fs::write(&path, b"\0edited\xfe").unwrap();
        review.platform.answer_confirmation(&asked, true);
        status(&mut review, STALE);
        assert_eq!(fs::read(&path).unwrap(), b"\0edited\xfe");
        assert_eq!(index(&review), both);

        // A side that is another one now.
        let asked = take_theirs(&mut review);
        let base = both.lines().next().unwrap();
        let id = base.split(' ').nth(1).unwrap();
        let entry = format!("100644 {id} 3\timage.bin\n");
        let list = review.root.join(".git/entry");
        fs::write(&list, entry).unwrap();
        let added = std::process::Command::new("git")
            .args(["update-index", "--index-info"])
            .current_dir(&review.root)
            .stdin(fs::File::open(&list).unwrap())
            .status();
        assert!(added.unwrap().success());
        let sides = index(&review);
        assert_ne!(sides, both);
        review.platform.shell_mut().set_status("");
        review.platform.answer_confirmation(&asked, true);
        status(&mut review, STALE);
        assert_eq!(fs::read(&path).unwrap(), b"\0edited\xfe");
        assert_eq!(index(&review), sides);

        // Nothing is lost while Git cannot write its index either.
        let lock = review.root.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        review.wait(|model| {
            let merged = model.files.first().and_then(|file| file.merged.as_ref());
            merged.is_some_and(|merged| merged.has_file == [true; 2])
        });
        let asked = take_theirs(&mut review);
        assert!(asked.question().detail.starts_with("Replace image.bin?"));
        review.platform.answer_confirmation(&asked, true);
        status(&mut review, "index.lock");
        assert_eq!(fs::read(&path).unwrap(), b"\0edited\xfe");
        assert_eq!(index(&review), sides);
        fs::remove_file(&lock).unwrap();
        let asked = take_theirs(&mut review);
        review.platform.answer_confirmation(&asked, true);
        status(&mut review, "Resolved the file");
        assert_eq!(fs::read(&path).unwrap(), b"\0base");
        assert_eq!(index(&review).lines().count(), 1);
    }

    #[test]
    fn a_staged_resolution_stays_when_the_file_is_deleted_or_edited() {
        let files = [("image.png", "\0base"), ("gone.txt", "old\n")];
        let mut review = Fixture::new(&files, |root| {
            let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
            git(root, &["switch", "-c", "topic"]);
            write("image.png", "\0theirs");
            fs::remove_file(root.join("gone.txt")).unwrap();
            git(root, &["commit", "-a", "-m", "Theirs"]);
            git(root, &["switch", "main"]);
            write("image.png", "\0ours");
            write("gone.txt", "new\n");
            git(root, &["commit", "-a", "-m", "Ours"]);
            stopped_git(root, &["merge", "topic"]);
            write("image.png", "\0resolved");
            write("gone.txt", "resolved\n");
            git(root, &["add", "."]);
            fs::remove_file(root.join("image.png")).unwrap();
            fs::remove_file(root.join("gone.txt")).unwrap();
        });
        let state = |review: &Fixture| {
            let output = std::process::Command::new("git")
                .args(["ls-files", "--stage"])
                .current_dir(&review.root)
                .output();
            let index = String::from_utf8(output.unwrap().stdout).unwrap();
            let disk = ["image.png", "gone.txt"].map(|name| fs::read(review.root.join(name)).ok());
            (index, disk)
        };
        let refuse = |review: &mut Fixture, path: &str, theirs| {
            let file = review.file(path).id.clone();
            review.platform.shell_mut().set_status("");
            review.send(ReviewEvent::Settle { file, theirs });
            await_git(&mut review.platform, |platform| {
                platform.shell().status() == RESOLVED
            });
        };
        let (index, gone) = state(&review);
        assert_eq!((index.lines().count(), &gone), (2, &[None, None]));
        for path in ["image.png", "gone.txt"] {
            for theirs in [false, true] {
                refuse(&mut review, path, theirs);
                assert_eq!(state(&review), (index.clone(), gone.clone()), "{path}");
            }
        }

        // Discard Changes brings them back, from the review and from the list.
        let image = review.file("image.png");
        assert!(image.discards);
        review.send(ReviewEvent::Discard(image.id.clone()));
        review.wait(|model| {
            (model.files.iter()).any(|file| file.path == "image.png" && file.state == Staged::Yes)
        });
        let root = review.root.clone();
        select_file(&mut review.platform, &root, "gone.txt".as_ref());
        review.platform.shell_mut().set_status("");
        let discard = CommandId::literal("git.discard-file");
        review.platform.execute(&discard, None).unwrap();
        await_git(&mut review.platform, |platform| {
            platform.shell().status() == "Restored the file"
        });
        let resolved = [Some(b"\0resolved".to_vec()), Some(b"resolved\n".to_vec())];
        assert_eq!(state(&review), (index.clone(), resolved));

        // Nor does a later edit take the place of what is staged.
        fs::write(review.root.join("gone.txt"), "edited\n").unwrap();
        review.wait(|model| {
            let mut files = model.files.iter();
            files.any(|file| file.working.as_deref() == Some("edited\n"))
        });
        assert!(!review.file("gone.txt").discards);
        refuse(&mut review, "gone.txt", false);
        assert_eq!(state(&review).0, index);
        assert_eq!(review.saved("gone.txt"), "edited\n");
    }

    #[test]
    fn what_git_could_not_merge_is_decided_in_the_review() {
        let files = [
            ("text.txt", "one\ntwo\n"),
            ("image.png", "\0base"),
            ("gone.txt", "old\n"),
        ];
        let mut review = Fixture::new(&files, |root| {
            let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
            git(root, &["switch", "-c", "topic"]);
            write("text.txt", "their one\ntwo\n");
            write("image.png", "\0theirs");
            fs::remove_file(root.join("gone.txt")).unwrap();
            git(root, &["commit", "-a", "-m", "Theirs"]);
            git(root, &["switch", "main"]);
            write("text.txt", "our one\ntwo\n");
            write("image.png", "\0ours");
            write("gone.txt", "new\n");
            git(root, &["commit", "-a", "-m", "Ours"]);
            write("apart.txt", "new\n");
            stopped_git(root, &["merge", "topic"]);
        });
        let model = review.model();
        let merge = model.merge.as_ref().unwrap();
        assert_eq!(merge.title, "Merging topic into main");
        let paths: Vec<_> = model.files.iter().map(|file| &*file.path).collect();
        assert_eq!(paths, ["gone.txt", "image.png", "text.txt", "apart.txt"]);
        let text = review.file("text.txt");
        assert_eq!(text.change, FileChange::Conflicted);
        assert_eq!(text.base.as_deref(), Some("our one\ntwo\n"));
        let before = &text.merged.as_ref().unwrap().before;
        assert_eq!(before.as_deref(), Some("one\ntwo\n"));
        // What `main` changed in the file is lost if it goes, as on `topic`.
        assert_eq!(review.file("gone.txt").base.as_deref(), Some("old\n"));

        // Nothing is resolved while there is something to decide.
        let check = |review: &mut Fixture, path: &str| {
            let (file, lines) = (review.file(path).id.clone(), None);
            review.try_send(ReviewEvent::Check { file, lines })
        };
        let refusal = check(&mut review, "text.txt").unwrap_err().to_string();
        assert!(
            refusal.contains("Decide the 1 conflict in text.txt first"),
            "{refusal}"
        );
        let session = review.enter("text.txt");
        session.edit("one\ntwo\n".into());
        check(&mut review, "text.txt").unwrap();
        let text = review.file("text.txt");
        assert_eq!(
            (text.state, text.checked.as_deref()),
            (Staged::Yes, Some("one\ntwo\n")),
            "it is shown before it is written"
        );
        review.settle();
        assert_eq!(review.staged("text.txt"), "one\ntwo\n");

        let settle = |review: &mut Fixture, path: &str, theirs| {
            let file = review.file(path).id.clone();
            review.send(ReviewEvent::Settle { file, theirs });
        };
        let is_resolved = |path: &'static str| {
            move |model: &ReviewModel| {
                (model.files.iter()).any(|file| file.path == path && file.state == Staged::Yes)
            }
        };
        settle(&mut review, "image.png", true);
        review.wait(is_resolved("image.png"));
        assert_eq!(review.saved("image.png"), "\0theirs");

        // What the user did in a file since then is not lost without a question.
        fs::write(review.root.join("gone.txt"), "edited\n").unwrap();
        settle(&mut review, "gone.txt", true);
        let mut question = None;
        await_git(&mut review.platform, |_| true);
        while question.is_none() {
            review.platform.pump();
            question = review.platform.shell_mut().take_confirmation();
        }
        let question = question.unwrap();
        assert!(
            question
                .question()
                .detail
                .contains("What you changed in it is lost")
        );
        review.platform.answer_confirmation(&question, false);
        settle(&mut review, "gone.txt", false);
        review.wait(is_resolved("gone.txt"));
        review.settle();
        assert_eq!(review.file("gone.txt").state, Staged::Yes);
        assert_eq!(review.saved("gone.txt"), "edited\n");
        assert_eq!(review.staged("gone.txt"), "edited\n");

        // It is taken back, and decided the other way.
        let file = review.file("gone.txt").id.clone();
        review.send(ReviewEvent::Uncheck { file, lines: None });
        review.settle();
        assert_eq!(review.file("gone.txt").change, FileChange::Conflicted);
        fs::write(review.root.join("gone.txt"), "new\n").unwrap();
        settle(&mut review, "gone.txt", true);
        review.wait(is_resolved("gone.txt"));
        assert!(!review.root.join("gone.txt").exists());
    }

    #[test]
    fn a_jump_to_a_changed_file_stays_in_the_review() {
        let files = [
            ("one.txt", "1\n2\n"),
            ("two.txt", "1\n2\n"),
            ("same.txt", "1\n"),
        ];
        let mut review = Fixture::new(&files, |root| {
            fs::write(root.join("one.txt"), "1\nchanged\n").unwrap();
            fs::write(root.join("two.txt"), "1\nchanged\n").unwrap();
        });
        let places = |platform: &Platform| {
            let shell = platform.shell();
            let name = |document: Option<&Document>| document.unwrap().title.clone();
            (
                shell.front_document().unwrap().id,
                name(shell.active_document()),
            )
        };
        review.enter("one.txt");
        let front = review.review;
        assert_eq!(places(&review.platform), (front, "one.txt".into()));

        // The other file was not open yet.
        let jump = |review: &mut Fixture, name: &str| {
            let path = review.root.join(name);
            retrowork_editor::open_source(review.platform.shell_mut(), &path, TextPoint::new(2, 1));
            review.platform.flush_requests().unwrap();
            await_git(&mut review.platform, |platform| {
                platform
                    .shell()
                    .active_document()
                    .unwrap()
                    .provider
                    .loaded()
                    == Some(Ok(()))
            });
            // The editor reports its caret.
            let shell = review.platform.shell_mut();
            let document = shell.active_document().unwrap().id;
            shell.set_cursor(document, TextPoint::new(2, 1));
        };
        jump(&mut review, "two.txt");
        assert_eq!(places(&review.platform), (front, "two.txt".into()));

        // A file without changes gets a tab, and Back returns to the review.
        jump(&mut review, "same.txt");
        assert_ne!(places(&review.platform).0, front);
        let back = CommandId::literal(retrowork_editor::COMMAND_BACK);
        review.platform.execute(&back, None).unwrap();
        await_git(&mut review.platform, |platform| {
            places(platform) == (front, "two.txt".into())
        });

        // Opening a file, unlike a jump, always gives it a tab.
        let file = review.file("two.txt").id.clone();
        review.send(ReviewEvent::OpenTab(file));
        let (tab, name) = places(&review.platform);
        assert!(tab != front && name == "two.txt");
    }

    /// Commits `files` to a branch of its own.
    fn branch(root: &Path, files: &[(&str, &str)]) {
        git(root, &["switch", "-q", "-c", "topic"]);
        for (name, text) in files {
            fs::write(root.join(name), text).unwrap();
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "Topic"]);
    }

    fn base(model: &ReviewModel) -> &str {
        &model.bases[model.base].label
    }

    #[test]
    fn changes_of_a_branch_are_reviewed_one_by_one() {
        let old: String = (1..=20).map(|line| format!("{line}\n")).collect();
        let new = old.replace("2\n3\n", "2\nthree\n");
        let mut review = Fixture::new(&[("list.txt", &old), ("note.txt", "old\n")], |root| {
            branch(root, &[("list.txt", &new), ("note.txt", "new\n")]);
        });
        // With nothing to commit, the review is about the whole branch.
        review.wait(|model| model.files.len() == 2);
        let model = review.model();
        assert_eq!((base(&model), model.boxes), ("main", Boxes::Review));
        assert_eq!(model.progress, Some((0, 2)));

        // What was typed just now is saved and marked with the rest.
        let list = review.file("list.txt").id.clone();
        let check = |lines: Option<_>| ReviewEvent::Check {
            file: list.clone(),
            lines: lines.map(|lines| vec![lines]),
        };
        let session = review.enter("list.txt");
        let edited = new.replace("18\n", "eighteen\n");
        session.edit(edited.as_str().into());
        review.send(check(Some(17..18)));
        let shown = review.file("list.txt");
        assert_eq!(shown.state, Staged::Partly);
        let only_second = old.replace("18\n", "eighteen\n");
        assert_eq!(shown.checked.as_deref(), Some(only_second.as_str()));
        review.wait_until_saved("list.txt", &edited);
        review.send(check(None));
        assert_eq!(review.model().progress, Some((1, 2)));
        assert_eq!(review.staged("list.txt"), new, "nothing is staged");

        // An edit after that is left to review, also while it is not saved.
        let more = format!("{edited}more\n");
        session.edit(more.as_str().into());
        review.send(ReviewEvent::ShowReviewed(false));
        assert_eq!(review.model().progress, Some((0, 2)));
        let paths = |model: &ReviewModel| {
            let paths = model.files.iter().map(|file| file.path.clone());
            paths.collect::<Vec<_>>()
        };
        assert_eq!(paths(&review.model()), ["list.txt", "note.txt"]);
        review.send(check(None));
        review.wait_until_saved("list.txt", &more);
        // The file is known although it is not shown.
        review.wait(|model| {
            let reviewed = model.reviewed.iter().map(|file| file.checked.as_deref());
            paths(model) == ["note.txt"] && reviewed.eq([Some(more.as_str())])
        });

        // What another program changes is all that shows of a reviewed file.
        fs::write(review.root.join("list.txt"), format!("0\n{more}")).unwrap();
        review.wait(|model| model.files.len() == 2);
        let left = review.file("list.txt");
        assert_eq!(left.base.as_deref(), Some(more.as_str()));
        assert_eq!(left.changes.len(), 1);

        // Going to a file that is reviewed shows the reviewed ones again.
        let note = review.file("note.txt").id.clone();
        let lines = None;
        review.send(ReviewEvent::Check { file: note, lines });
        assert_eq!(paths(&review.model()), ["list.txt"]);
        let git = review.platform.services().get::<Git>().unwrap();
        git.show_in_front_review(review.platform.shell(), &review.root, "note.txt".as_ref());
        assert!(!review.model().hides_reviewed);
        let note = review.file("note.txt");
        assert_eq!(note.state, Staged::Yes);
        review.send(ReviewEvent::Uncheck {
            file: note.id.clone(),
            lines: None,
        });
        assert_eq!(review.model().progress, Some((0, 2)));

        // A new file has no older text that the button could bring back.
        assert!(note.discards);
        review.send(ReviewEvent::Compare("commit".into()));
        let model = review.model();
        assert_eq!((base(&model), model.boxes), ("Last commit", Boxes::Stage));
        assert_eq!(paths(&model), ["list.txt"]);
    }

    #[test]
    fn the_files_of_a_branch_are_listed_with_their_marks() {
        let mut review = Fixture::new(&[("list.txt", "old\n"), ("note.txt", "old\n")], |root| {
            branch(root, &[("list.txt", "new\n"), ("note.txt", "new\n")]);
        });
        review.wait(|model| model.files.len() == 2);
        review.platform.shell_mut().show_view(ViewId::literal(VIEW));
        let rows = |review: &Fixture| -> Vec<_> {
            let tree = changes_rows(&review.platform);
            let row = |row: &TreeNode| (row.label.clone(), row.detail.clone(), row.check);
            tree.visible().iter().map(|(_, node)| row(node)).collect()
        };
        let all = |detail: &str| ("Since main".to_owned(), Some(detail.to_owned()), None);
        let file = |name: &str, check| (name.to_owned(), None, Some(check));
        assert_eq!(
            rows(&review),
            [
                all("0 of 2 reviewed"),
                file("list.txt", Staged::No),
                file("note.txt", Staged::No),
            ]
        );

        // A checkbox marks the file in the review, and takes the marks again.
        let row = |review: &Fixture, name: &str| {
            let tree = changes_rows(&review.platform);
            let row = (tree.visible().iter())
                .find_map(|(_, row)| (row.label == name).then(|| row.id.clone()));
            row.unwrap()
        };
        let note = row(&review, "note.txt");
        send(&mut review.platform, ViewEvent::TreeCheck(note.clone())).unwrap();
        assert_eq!(review.file("note.txt").state, Staged::Yes);
        assert_eq!(rows(&review)[0], all("1 of 2 reviewed"));
        send(&mut review.platform, ViewEvent::TreeCheck(note.clone())).unwrap();
        assert_eq!(review.file("note.txt").state, Staged::No);

        // The review goes to the file of a row, and the list to that of the
        // user. It is not a change that could be staged.
        send(&mut review.platform, ViewEvent::TreeSelect(note)).unwrap();
        let shown = review.model().reveal.clone().unwrap().file;
        assert_eq!(shown, review.file("note.txt").id);
        let session = review.enter("list.txt");
        let selected = changes_rows(&review.platform).selected;
        assert_eq!(selected, Some(row(&review, "list.txt")));
        let stage = CommandId::literal("git.stage-file");
        assert!(review.platform.execute(&stage, None).is_err());

        // Unsaved edits are new, also in a file that was reviewed.
        let list = selected.unwrap();
        send(&mut review.platform, ViewEvent::TreeCheck(list.clone())).unwrap();
        assert_eq!(rows(&review)[1], file("list.txt", Staged::Yes));
        session.edit("newer\n".into());
        send(&mut review.platform, ViewEvent::TreeSelect(list)).unwrap();
        assert_eq!(rows(&review)[1], file("list.txt", Staged::Partly));
    }

    #[test]
    fn uses_of_a_changed_function_are_shown_beside_the_changes() {
        let text = |call: usize| -> String {
            let line = |line| match line == call {
                true => "    changed()\n".into(),
                false => format!("{line}\n"),
            };
            (0..30).map(line).collect()
        };
        let files = [
            (".gitignore", "ignored.txt\n"),
            ("b.txt", &text(4)),
            ("lib.txt", "changed\n1\n"),
            ("other.txt", &text(8)),
            ("z.txt", &text(20)),
        ];
        let mut review = Fixture::new(&files, |root| {
            let other = format!("new\n{}", text(8));
            branch(root, &[("lib.txt", "changed\n2\n"), ("other.txt", &other)]);
            fs::write(root.join("ignored.txt"), text(1)).unwrap();
        });
        review.wait(|model| model.files.len() == 2);
        let root = review.root.clone();
        let place = |file: &str, line| FileLine {
            file: root.join(file),
            line,
        };
        let uses = |definition: FileLine, asked: FileLine, uses: &[(&str, usize)]| {
            let uses = (uses.iter()).map(|(file, line)| ReviewUse {
                place: place(file, *line),
                within: Some(line - 1),
            });
            ReviewEvent::ShowUses(ReviewUses {
                name: "changed".into(),
                asked,
                definition,
                uses: uses.collect(),
            })
        };
        let first = || {
            let places = [
                ("ignored.txt", 1),
                ("/outside/its.txt", 1),
                ("other.txt", 9),
                ("z.txt", 20),
                ("b.txt", 4),
            ];
            uses(place("lib.txt", 0), place("lib.txt", 1), &places)
        };
        let listed = |model: &ReviewModel| -> Vec<_> {
            let lines = |file: &ReviewFile| file.uses.as_ref().map(|uses| uses.lines.clone());
            let row = |file: &Arc<ReviewFile>| (file.path.clone(), file.change, lines(file));
            model.files.iter().map(row).collect()
        };
        let row = |path: &str, change, lines| (path.to_owned(), change, lines);
        let changed = |path: &str, lines| row(path, FileChange::Modified, lines);
        let brought = |path: &str, line| row(path, FileChange::Unchanged, Some(vec![line]));

        // The files without changes follow the one the user asked in.
        review.send(first());
        let status = review.platform.shell().status().to_owned();
        assert_eq!(
            status,
            "Found 4 uses of `changed` in 4 files and 1 outside this worktree"
        );
        review.wait(|model| model.files.len() == 4);
        let model = review.model();
        assert_eq!(
            listed(&model),
            [
                changed("lib.txt", Some(vec![])),
                brought("b.txt", 4),
                brought("z.txt", 20),
                changed("other.txt", Some(vec![9])),
            ]
        );
        assert_eq!(model.progress, Some((0, 2)), "they need no review");
        let shown = model.uses.clone().unwrap();
        assert_eq!((shown.count, shown.missing), (5, 2));
        let goal = model.reveal.clone().unwrap();
        assert_eq!(
            (goal.file, goal.line),
            (review.file("b.txt").id.clone(), Some(4))
        );

        // A file with uses stays when only what is left is shown.
        let lib = review.file("lib.txt").id.clone();
        let lines = None;
        review.send(ReviewEvent::Check { file: lib, lines });
        review.send(ReviewEvent::ShowReviewed(false));
        assert_eq!(review.model().files.len(), 4);
        review.send(ReviewEvent::ShowReviewed(true));

        // The next question from there keeps the place and what was edited.
        let session = review.enter("b.txt");
        session.edit(format!("new\n{}", text(4)).into());
        review.platform.pump();
        let next = uses(place("b.txt", 0), place("b.txt", 5), &[("lib.txt", 1)]);
        review.send(next);
        review.wait(|model| model.reveal.as_ref().is_some_and(|goal| goal.number == 2));
        assert_eq!(
            listed(&review.model()),
            [
                changed("lib.txt", Some(vec![1])),
                row("b.txt", FileChange::Unchanged, Some(vec![])),
                changed("other.txt", None),
            ]
        );

        // Without the uses the user is back where they asked first.
        session.edit(text(4).as_str().into());
        review.platform.pump();
        review.send(ReviewEvent::HideUses);
        let model = review.model();
        assert_eq!(model.uses, None);
        let goal = model.reveal.clone().unwrap();
        assert_eq!(
            (goal.file, goal.line),
            (review.file("lib.txt").id.clone(), Some(1))
        );

        // The same question for a second time hides the uses too.
        review.send(first());
        assert!(review.model().uses.is_some());
        review.send(first());
        assert_eq!(review.model().uses, None);
    }

    #[test]
    fn the_changes_of_an_open_file_go_back_to_the_older_text() {
        let mut review = Fixture::new(&[("note.txt", "old\n")], |root| {
            branch(root, &[("note.txt", "new\n"), ("fresh.txt", "new\n")]);
        });
        review.wait(|model| model.files.len() == 2);
        let note = review.file("note.txt").id.clone();
        let refusal = review.try_send(ReviewEvent::Discard(note.clone()));
        assert!(refusal.unwrap_err().to_string().contains("open text"));
        assert!(!review.file("fresh.txt").discards);
        let session = review.enter("note.txt");
        review.send(ReviewEvent::Discard(note));
        assert_eq!(session.text(), "old\n");
        review.wait_until_saved("note.txt", "old\n");
        assert_eq!(review.staged("note.txt"), "new\n", "the index stays");
    }

    #[test]
    fn a_review_starts_as_the_last_one_of_its_branch() {
        let mut review = Fixture::new(&[("note.txt", "old\n")], |root| {
            branch(root, &[("note.txt", "new\n")]);
            fs::write(root.join("note.txt"), "newer\n").unwrap();
        });
        let shows = |base_now: &'static str| {
            move |model: &ReviewModel| base(model) == base_now && !model.files.is_empty()
        };
        review.wait(shows("Last commit"));
        review.send(ReviewEvent::Compare("branch:refs/heads/main".into()));
        review.wait(shows("main"));
        review.platform.close_document(review.review);
        open_review(review.platform.shell_mut(), &review.root, None, None);
        review.platform.flush_requests().unwrap();
        review.review = review.platform.shell().active_document().unwrap().id;
        review.wait(shows("main"));

        // Another branch has its own.
        git(&review.root, &["switch", "-q", "-c", "other"]);
        review.wait(shows("Last commit"));
        git(&review.root, &["switch", "-q", "topic"]);
        review.wait(shows("main"));
    }

    #[test]
    fn a_dialog_finds_any_other_text_to_compare_with() {
        let mut review = Fixture::new(&[("note.txt", "old\n")], |root| {
            git(root, &["tag", "v1"]);
            branch(root, &[("note.txt", "new\n")]);
            fs::write(root.join("note.txt"), "newer\n").unwrap();
        });
        assert_eq!(base(&review.model()), "Last commit");
        let view = ViewId::literal("git.compare");
        let rows = |review: &Fixture| match review.platform.view_content(&view) {
            Some(ViewContent::Tree(tree)) => tree,
            _ => panic!("the dialog has a list"),
        };
        // The dialog opens at once with what the review offers anyway.
        let open = |review: &mut Fixture| {
            review.send(ReviewEvent::Compare(CHOOSE.into()));
            let shell = review.platform.shell();
            assert!(shell.active_view(ViewLocation::Dialog).is_some());
            let tree = rows(review);
            assert_eq!(tree.roots[0].label, "Last commit");
            let caption = tree.input.unwrap().caption;
            assert_eq!(caption.unwrap(), "Reading commits, branches and tags…");
            await_git(&mut review.platform, |platform| {
                match platform.view_content(&view) {
                    Some(ViewContent::Tree(tree)) => tree.input.unwrap().caption.is_none(),
                    _ => false,
                }
            });
        };
        let send = |review: &mut Fixture, event| {
            let dialog = ViewTarget::View(view.clone());
            review.platform.view_event(&dialog, event).unwrap();
        };
        open(&mut review);
        let labels = |tree: &TreeModel| {
            let labels = tree.roots.iter().map(|row| row.label.clone());
            labels.collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&rows(&review)),
            [
                "Last commit",
                "Staged",
                "main",
                "Topic",
                "Base",
                "topic",
                "v1"
            ]
        );

        // Enter takes the first match, and an exact name comes first.
        send(&mut review, ViewEvent::InputEdited("TOPIC".into()));
        let tree = rows(&review);
        assert_eq!(labels(&tree), ["Topic", "topic", "Last commit"]);
        assert_eq!(tree.selected.as_ref(), Some(&tree.roots[0].id));
        send(&mut review, ViewEvent::InputEdited("v1".into()));
        send(&mut review, ViewEvent::InputSubmitted("v1".into()));
        let shell = review.platform.shell();
        assert!(shell.active_view(ViewLocation::Dialog).is_none());
        review.wait(|model| base(model).ends_with(" Base") && model.files.len() == 1);
        assert_eq!(review.file("note.txt").base.as_deref(), Some("old\n"));

        // Anything else is a revision in the way that Git writes it.
        open(&mut review);
        send(&mut review, ViewEvent::InputEdited("HEAD~7".into()));
        assert!(rows(&review).roots.is_empty());
        send(&mut review, ViewEvent::InputSubmitted("HEAD~7".into()));
        let caption = rows(&review).input.unwrap().caption;
        assert_eq!(caption.as_deref(), Some("Looking for this commit…"));
        await_git(&mut review.platform, |platform| {
            let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
                panic!("the dialog is still open");
            };
            tree.input.unwrap().caption.as_deref() == Some("There is no commit HEAD~7")
        });
        send(&mut review, ViewEvent::InputSubmitted("HEAD~0".into()));
        review.wait(|model| base(model).ends_with(" Topic"));
        assert_eq!(review.file("note.txt").base.as_deref(), Some("new\n"));

        // The other button shows what a single commit changed.
        open(&mut review);
        let tree = rows(&review);
        let mut commits = tree
            .roots
            .iter()
            .filter(|row| row.label.ends_with(" Topic"));
        let commit = commits.next().unwrap().id.clone();
        send(&mut review, ViewEvent::TreeSelect(commit));
        let alone = ViewEvent::InputAction {
            action: compare::ALONE.into(),
            text: String::new(),
        };
        send(&mut review, alone);
        review.wait(|model| base(model) == "Commit 1 of 1: Topic" && !model.files.is_empty());
        assert_eq!(review.file("note.txt").base.as_deref(), Some("old\n"));
    }

    #[test]
    fn the_commits_of_a_branch_are_reviewed_one_after_the_other() {
        let files = [("list.txt", "old\n"), ("note.txt", "old\n")];
        let mut review = Fixture::new(&files, |root| {
            branch(root, &[("note.txt", "new\n")]);
            fs::write(root.join("list.txt"), "new\n").unwrap();
            git(root, &["commit", "-a", "-m", "List"]);
        });
        let [next, previous] =
            [compare::NEXT_COMMIT, compare::PREVIOUS_COMMIT].map(CommandId::literal);
        review.wait(|model| model.files.len() == 2);
        assert_eq!(review.model().steps, None);
        for (command, label, file) in [
            (&next, "Commit 1 of 2: Topic", "note.txt"),
            (&next, "Commit 2 of 2: List", "list.txt"),
            (&previous, "Commit 1 of 2: Topic", "note.txt"),
        ] {
            let before = review.model();
            review.platform.execute(command, None).unwrap();
            // The changes stay in view until the others were read.
            let model = review.model();
            assert!(model.is_reading);
            assert_eq!((base(&model), &model.files), (base(&before), &before.files));
            review.wait(|model| !model.is_reading);
            let model = review.model();
            assert_eq!(base(&model), label);
            let shown: Vec<_> = model.files.iter().map(|file| file.path.as_str()).collect();
            assert_eq!(shown, [file]);
            assert_eq!(model.steps, Some([previous.clone(), next.clone()]));
        }
        let reason = review.platform.command_disabled_reason(&previous, None);
        let first = "This is the first commit of the branch";
        assert_eq!(reason.as_deref(), Some(first));
        assert_eq!(review.platform.command_disabled_reason(&next, None), None);
    }

    #[test]
    fn only_a_worktree_can_be_reviewed() {
        let directory = tempfile::tempdir().unwrap();
        let mut platform = platform();
        open_review(platform.shell_mut(), directory.path(), None, None);
        platform.flush_requests().unwrap();
        let review = platform.shell().active_document().unwrap().id;
        await_git(&mut platform, |platform| {
            let Some(ViewContent::Review(model)) = platform.document_content(review) else {
                panic!("expected a review");
            };
            assert!(model.files.is_empty());
            model.empty_hint == "There is no Git worktree here"
        });
    }
}
