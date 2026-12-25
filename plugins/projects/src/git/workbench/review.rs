//! The review of a worktree: a document that shows its changed files, which
//! the user edits, stages and undoes there.

use std::{ops::Range, rc::Weak};

use retrowork_editor::{DOCUMENT_SOURCE, DefaultStyle};
use retrowork_platform::{
    CommandDefinition, Document, DocumentFactory, DocumentKind, GutterClick, MenuContext,
    NativeValue, OpenedDocument, SourceStyle,
    changes::{Staged, line_changes, take_changes},
    document_session::SourceEvent,
    review::{FileChange, ReviewBase, ReviewEvent, ReviewFile, ReviewModel, ReviewPlace},
};

use super::*;
use crate::git::{
    mutation::{self, Target},
    review::{Snapshot, is_worktree},
};

/// The kind of a review. Its resource is the root of the worktree.
pub(super) const KIND: &str = "git.review";
/// Opens the review at the file the user is in.
pub(super) const REVIEW: &str = "git.review";

/// Asks an open review to go to the file with this id, and there to a
/// zero-based line of the working text.
#[derive(Clone, Debug, PartialEq)]
struct ShowFile(String, Option<usize>);

/// What a review compares the files with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Base {
    #[default]
    Commit,
    Index,
}

impl Base {
    const ALL: [Self; 2] = [Self::Commit, Self::Index];

    fn id(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Index => "index",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Commit => "Last commit",
            Self::Index => "Staged",
        }
    }

    fn files(self, snapshot: &Snapshot) -> &[Arc<ReviewFile>] {
        match self {
            Self::Commit => &snapshot.commit,
            Self::Index => &snapshot.index,
        }
    }
}

/// How a staged state gets into the index.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Write {
    /// As `git add` does it, with the file on disk.
    Add,
    /// As `git reset` does it, with the last commit.
    Reset,
    /// With this text in place of the entry it was made from.
    Text(Arc<str>),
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
    staged: Option<Arc<str>>,
    in_index: Staged,
    write: Write,
    progress: Progress,
}

impl Asked {
    /// `file` as it is once this is staged.
    fn apply(&self, file: &ReviewFile, base: Base) -> ReviewFile {
        let mut file = file.clone();
        file.staged.clone_from(&self.staged);
        file.in_index = self.in_index;
        if base == Base::Index {
            file.base.clone_from(&self.staged);
            file.in_index = Staged::No;
            let [old, new] = [&file.base, &file.working].map(|text| text.as_deref().unwrap_or(""));
            file.changes = line_changes(old, new).into();
        }
        file
    }
}

#[derive(Default)]
struct State {
    /// What the worker read last, or why it could not.
    snapshot: Option<Result<Snapshot, String>>,
    base: Base,
    /// The ids of the index entries that the staged texts are from.
    entries: BTreeMap<String, Option<String>>,
    asked: BTreeMap<String, Asked>,
    /// The file the user was in when its changes were committed or discarded
    /// elsewhere. It does not stay listed without changes.
    done: Option<String>,
    reveal: Option<ReviewPlace>,
    style: SourceStyle,
    model: Rc<ReviewModel>,
}

impl State {
    /// Brings the model up to date with the rest.
    fn refresh(&mut self) {
        let mut model = ReviewModel {
            bases: (Base::ALL.iter())
                .map(|base| ReviewBase {
                    id: base.id().into(),
                    label: base.label().into(),
                })
                .collect(),
            base: self.base as usize,
            stages: true,
            reveal: self.reveal.clone(),
            style: self.style.clone(),
            ..ReviewModel::default()
        };
        match &self.snapshot {
            None => model.empty_hint = "Reading the changes…".into(),
            Some(Err(reason)) => model.empty_hint.clone_from(reason),
            Some(Ok(snapshot)) => {
                let files = self.base.files(snapshot).iter();
                model.files = files
                    .map(|file| match self.asked.get(&file.id) {
                        Some(asked) => Arc::new(asked.apply(file, self.base)),
                        None => Arc::clone(file),
                    })
                    .collect();
                model.note.clone_from(&snapshot.note);
                model.empty_hint = match self.base {
                    Base::Index if !snapshot.commit.is_empty() => {
                        "Every change is staged. Compare with the last commit to see them.".into()
                    }
                    _ => "There is nothing to review: no file differs from the last commit.".into(),
                };
            }
        }
        if *self.model != model {
            self.model = Rc::new(model);
        }
    }
}

/// An open review of one worktree. It lives as long as its document.
pub(super) struct Review {
    root: PathBuf,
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
    fn file(&self, id: &str) -> Option<Arc<ReviewFile>> {
        let state = self.state.borrow();
        state.model.files.iter().find(|file| file.id == id).cloned()
    }

    /// Whether the file `id` stays listed while the user is in it, also once
    /// it has no changes left. That keeps undo at hand.
    fn keeps(&self, id: &str) -> bool {
        let state = self.state.borrow();
        state.done.as_deref() != Some(id) && state.model.files.iter().any(|file| file.id == id)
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
            if let Some(Ok(snapshot)) = &state.snapshot {
                let listed = |base: Base| base.files(snapshot).iter().any(|file| file.id == id);
                if !listed(state.base) && listed(Base::Commit) {
                    state.base = Base::Commit;
                }
            }
            let number = state.reveal.as_ref().map_or(0, |place| place.number) + 1;
            state.reveal = Some(ReviewPlace {
                number,
                file: id,
                line,
            });
        });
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

    /// Shows what the worker read after the write `written`.
    fn publish(&self, written: u64, snapshot: Result<Snapshot, String>) {
        self.update(|state| {
            state.asked.retain(
                |_, asked| !matches!(asked.progress, Progress::Written(number) if number <= written),
            );
            if let Ok(snapshot) = &snapshot {
                state.entries.clone_from(&snapshot.entries);
                let unchanged =
                    |id: &str| (snapshot.commit.iter()).any(|f| f.id == id && f.changes.is_empty());
                state.done.take_if(|id| !unchanged(id));
            }
            state.snapshot = Some(snapshot);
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
        let git = (cx.services.get::<Git>())
            .ok_or_else(|| CommandError::failed("Git is not available"))?;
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
    fn list(&self) -> Vec<Rc<Review>> {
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

fn target(review: &Review, file: &ReviewFile, staged: bool) -> Result<Target, CommandError> {
    let path = navigation::file_id_path(&file.id)
        .ok_or_else(|| CommandError::failed("The file is no longer listed"))?;
    let renamed_from = file.old_path.as_ref().filter(|_| staged);
    Ok(Target {
        root: review.root.clone(),
        path: path.into_owned(),
        staged,
        kind: Kind::Modified,
        renamed_from: renamed_from.map(PathBuf::from),
    })
}

impl Git {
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
            let (root, file) = (git.place_to_review(cx.shell, clicked)).ok_or_else(no_worktree)?;
            let line = clicked.map(|click| click.line - 1);
            open_review(cx.shell, &root, file.as_deref(), line);
            Ok(())
        });
        cx.register_command(command.available_when(move |shell, _, _| {
            let place = available.place_to_review(shell, None);
            place.map(drop).ok_or_else(|| no_worktree().to_string())
        }))?;
        for kind in [Kind::Added, Kind::Modified, Kind::Deleted] {
            let context = MenuContext::Gutter(mark_kind(kind));
            cx.context_menu_item(context, "review", "Review This Change", id.clone(), None, 0)?;
        }
        let menu = MenuId::literal(retrowork_platform::core::MENU_VIEW);
        cx.menu_item(menu, "review", "Review Changes", id.clone(), None, 164)?;
        cx.key_binding("ctrl-alt-e", id.clone(), None)?;
        cx.command_keywords(&id, &["diff", "compare"])?;
        cx.toolbar_item(
            "review",
            "Review Changes",
            Some("git-compare"),
            id,
            None,
            400,
        )
    }

    /// The worktree to review and the file to go to: the one that was clicked
    /// or is in front, or the worktree chosen in Changes.
    fn place_to_review(
        &self,
        shell: &Shell,
        clicked: Option<GutterClick>,
    ) -> Option<(PathBuf, Option<PathBuf>)> {
        let document = match clicked {
            Some(click) => shell.document(click.document),
            None => shell.active_document(),
        };
        let repos = self.repositories.borrow();
        let within = document.and_then(Document::backing_file).and_then(|path| {
            let roots = (repos.worktrees.keys()).filter(|root| path.starts_with(root));
            let root = roots.max_by_key(|root| root.components().count())?;
            Some((root.clone(), path.strip_prefix(root).ok()?.to_owned()))
        });
        match within {
            Some((root, file)) => {
                let status = repos.worktrees[&root].as_ref().ok();
                let changed = status.is_some_and(|status| status.files.contains_key(&file));
                Some((root, changed.then_some(file)))
            }
            None => {
                drop(repos);
                Some((self.commit_root()?, None))
            }
        }
    }

    /// Goes to `file` when the review of its worktree is in front.
    pub(super) fn show_in_front_review(&self, shell: &Shell, root: &Path, file: &Path) {
        let front = shell.front_document();
        if front
            .is_some_and(|front| front.kind.as_str() == KIND && Path::new(&front.resource) == root)
        {
            for review in self.reviews.list() {
                if review.root == root {
                    review.show(navigation::file_id(file), None);
                }
            }
        }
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

    /// What the worker has to read: the worktree of each open review, and the
    /// files that stay listed although Git may call them unchanged. These are
    /// the ones with unsaved edits and the one that the user works in.
    pub(super) fn wanted_reviews(
        &self,
        cx: &CommandContext<'_>,
    ) -> BTreeMap<PathBuf, BTreeSet<PathBuf>> {
        let reviews = self.reviews.list();
        if reviews.is_empty() {
            return BTreeMap::new();
        }
        let style = (cx.services.get::<DefaultStyle>()).map(|style| style.get());
        let front = cx.shell.active_document().map(|document| document.id);
        reviews
            .into_iter()
            .map(|review| {
                if let Some(style) = &style
                    && review.state.borrow().style != *style
                {
                    review.update(|state| state.style.clone_from(style));
                }
                let keep = (cx.shell.documents().iter())
                    .filter(|document| document.kind.as_str() == DOCUMENT_SOURCE)
                    .filter_map(|document| {
                        let path = document.backing_file()?.strip_prefix(&review.root).ok()?;
                        let unsaved = (document.provider.session())
                            .is_some_and(|session| session.status().dirty);
                        let used = front == Some(document.id);
                        (unsaved || used && review.keeps(&navigation::file_id(path)))
                            .then(|| path.to_owned())
                    })
                    .collect();
                (review.root.clone(), keep)
            })
            .collect()
    }

    /// Shows what the worker read, unless it started before the last write.
    /// Another reading follows then.
    pub(super) fn publish_reviews(
        &self,
        written: u64,
        snapshots: Vec<(PathBuf, Result<Snapshot, String>)>,
    ) {
        if written < self.written.get() {
            return;
        }
        let reviews = self.reviews.list();
        for (root, snapshot) in snapshots {
            for review in reviews.iter().filter(|review| review.root == root) {
                review.publish(written, snapshot.clone());
            }
        }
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
                let mut result = Ok(());
                for file in files.iter().filter_map(|id| review.file(id)) {
                    match working_file(&file.file) {
                        Ok(Some(path)) => {
                            let kind = DocumentKind::literal(DOCUMENT_SOURCE);
                            cx.shell.hold_document(host, kind, path);
                        }
                        Ok(None) => {}
                        Err(error) => result = Err(error),
                    }
                }
                result
            }
            ReviewEvent::Compare(id) => {
                if let Some(base) = Base::ALL.into_iter().find(|base| base.id() == id) {
                    review.update(|state| state.base = base);
                }
                Ok(())
            }
            ReviewEvent::Stage { file, lines } => {
                self.stage(review, &*listed(file)?, lines.as_ref(), cx)
            }
            ReviewEvent::Unstage { file, lines } => {
                self.unstage(review, &*listed(file)?, lines.as_ref(), cx);
                Ok(())
            }
            ReviewEvent::Discard(file) => self.discard_file(review, &*listed(file)?, cx),
            ReviewEvent::OpenTab(file) => {
                let file = listed(file)?;
                if open_working_file(cx.shell, &file.file)? {
                    Ok(())
                } else {
                    Err(CommandError::failed("The file is gone from disk"))
                }
            }
        }
    }

    /// Stages changes of a file as the editor shows them. Unsaved edits are
    /// saved first, exactly as they are, so that the disk is not behind.
    fn stage(
        &self,
        review: &Review,
        file: &ReviewFile,
        lines: Option<&Range<usize>>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if lines.is_some() && file.change == FileChange::Conflicted {
            return Err(CommandError::failed(
                "Resolve the conflicts first, then stage the whole file",
            ));
        }
        let shown = open_document(cx.shell, &file.file)
            .and_then(|document| document.provider.session())
            .map(|session| session.text().to_string().into());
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
        let staged = file.staged.as_deref().unwrap_or_default();
        let Some(next) = take_changes(staged, text, lines) else {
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
    /// the editor stays as it is.
    fn unstage(
        &self,
        review: &Review,
        file: &ReviewFile,
        lines: Option<&Range<usize>>,
        cx: &mut CommandContext<'_>,
    ) {
        let committed = review.committed(&file.id);
        let next = match (lines, &committed, &file.staged) {
            (Some(lines), Some(committed), Some(staged)) => {
                match take_changes(staged, committed, lines) {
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
        let task = self.actions.write_task.clone();
        let (root, file) = (review.root.clone(), id.clone());
        let started = target.and_then(|target| {
            self.work(
                move || match write {
                    Write::Text(text) => {
                        mutation::stage_text(&task, &target, expected.as_deref(), &text).map(Some)
                    }
                    Write::Add | Write::Reset => {
                        mutation::file(&task, &target)?;
                        mutation::entry_id(&target)
                    }
                },
                move |git, result, cx| {
                    git.actions.busy.set(false);
                    git.finish_write(&root, &file, result, cx);
                },
            )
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
            cx.shell.output().append(error, Tone::Error);
            cx.shell.set_status(error);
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
        let from_commit = review.state.borrow().base == Base::Commit;
        let staged = from_commit && file.in_index != Staged::No;
        let mut target = target(review, file, false)?;
        target.kind = match file.change {
            FileChange::Added => Kind::Added,
            FileChange::Deleted => Kind::Deleted,
            FileChange::Modified => Kind::Modified,
            FileChange::Conflicted => Kind::Conflicted,
            FileChange::Renamed => Kind::Renamed,
        };
        let document = open_document(cx.shell, &file.file);
        let session = document.and_then(|document| document.provider.session());
        let (Kind::Modified, Some(session), Some(base)) = (target.kind, session, &file.base) else {
            return self.discard(target, staged, cx);
        };
        if let Some(reason) =
            (cx.shell).file_reservation_reason(&session.path(), session.file_identity())
        {
            return Err(CommandError::failed(reason));
        }
        session
            .replace(session.revision(), ropey::Rope::from_str(base), None)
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

fn no_worktree() -> CommandError {
    CommandError::failed("Open a project inside a Git worktree")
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

impl DocumentFactory for Git {
    fn open(&self, root: &str, _: &mut CommandContext<'_>) -> Result<OpenedDocument, CommandError> {
        let path = PathBuf::from(root);
        if !is_worktree(&path) {
            return Err(CommandError::failed(format!(
                "Cannot review {root}: it is not a Git worktree"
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
        Platform, TextPoint, ViewTarget, document_session::DocumentSession, review::ReviewFile,
    };

    use super::{
        super::tests::{await_git, platform},
        *,
    };
    use crate::git::repository::tests::{git, init};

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
            let mut platform = platform();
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

        /// Waits until the file on disk has `text`. Saving ends on its own.
        fn wait_until_saved(&mut self, path: &str, text: &str) {
            let file = self.root.join(path);
            await_git(&mut self.platform, |_| {
                fs::read_to_string(&file).unwrap() == text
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
                .map(|file| (file.path.clone(), file.change, file.in_index))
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
        assert_eq!(both.staged.as_deref(), Some("next\n"));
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
        let stage = |lines| ReviewEvent::Stage {
            file: file.clone(),
            lines,
        };

        // The unsaved edit is a second change. Staging it saves it first.
        let session = review.enter("list.txt");
        let edited = new.replace("18\n", "eighteen\n");
        session.edit(edited.as_str().into());
        review.send(stage(Some(17..18)));
        let shown = review.file("list.txt");
        assert_eq!(shown.in_index, Staged::Partly, "shown before it is done");
        let only_second = old.replace("18\n", "eighteen\n");
        review.settle();
        assert_eq!(review.staged("list.txt"), only_second);
        review.wait_until_saved("list.txt", &edited);

        // Both changes, one of them out again, and then the other.
        review.send(stage(Some(2..3)));
        await_git(&mut review.platform, |_| true);
        review.wait(|model| model.files[0].in_index == Staged::Yes);
        let unstage = |lines| ReviewEvent::Unstage {
            file: file.clone(),
            lines,
        };
        review.send(unstage(Some(17..18)));
        review.send(unstage(Some(2..3)));
        assert_eq!(review.file("list.txt").in_index, Staged::No);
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
        assert_eq!(review.file("list.txt").in_index, Staged::No);
    }

    #[test]
    fn a_failed_write_shows_what_is_staged_really() {
        let mut review = Fixture::new(&[("note.txt", "old\n")], |root| {
            fs::write(root.join("note.txt"), "new\n").unwrap();
            fs::write(root.join(".git/index.lock"), "").unwrap();
        });
        let file = review.file("note.txt").id.clone();
        review.send(ReviewEvent::Stage { file, lines: None });
        assert_eq!(review.file("note.txt").in_index, Staged::Yes);
        review.wait(|model| model.files[0].in_index == Staged::No);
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
        let mut question = None;
        await_git(&mut review.platform, |_| true);
        while question.is_none() {
            review.platform.pump();
            question = review.platform.shell_mut().take_confirmation();
        }
        (review.platform).answer_confirmation(&question.unwrap(), true);
        review.wait(|model| model.files.len() == 1);
        assert!(!review.root.join("fresh.txt").exists());

        let renamed = id(&review, "to.txt");
        let refusal = review.try_send(ReviewEvent::Discard(renamed));
        assert!(refusal.unwrap_err().to_string().contains("rename"));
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
        assert_eq!(places(&review.platform), (front, "two.txt".into()));

        // Opening a file, unlike a jump, always gives it a tab.
        let file = review.file("two.txt").id.clone();
        review.send(ReviewEvent::OpenTab(file));
        let (tab, name) = places(&review.platform);
        assert!(tab != front && name == "two.txt");
    }

    #[test]
    fn only_a_worktree_can_be_reviewed() {
        let directory = tempfile::tempdir().unwrap();
        let mut platform = platform();
        open_review(platform.shell_mut(), directory.path(), None, None);
        let error = platform.flush_requests().unwrap_err().to_string();
        assert!(error.contains("not a Git worktree"), "{error}");
        let review = CommandId::literal(REVIEW);
        assert!(platform.execute(&review, None).is_err());
    }
}
