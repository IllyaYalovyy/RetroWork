//! Publishes Git snapshots through existing project, view and document contributions.

mod actions;
mod affected;
mod blame;
mod branches;
mod changes;
mod compare;
mod conflicts;
mod history;
mod order;
mod repeat;
mod review;
mod sync;
mod trials;
mod uses;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Instant,
};

use retrowork_platform::{
    DocumentId, DocumentObserver, GutterMark, GutterShape, Inbox, MAX_GUTTER_MARKS, ProfileSpec,
    RowMark, Severity, StatusLabel, StatusPart, changes::Staged,
};

use super::{
    marks::Marks,
    merge::{self, Merge},
    mutation::Target,
    repository::{self, FileStatus, Kind, Status},
    review::{Reader, Snapshot, Wanted},
    upstream::{Upstream, commits, number},
};
use crate::*;

const VIEW: &str = "git.changes";
const COMMAND: &str = "git.show-changes";
const POLL: Duration = Duration::from_secs(2);
const DEBOUNCE: Duration = Duration::from_millis(120);
/// The most deleted files that a project tree lists.
const MAX_DELETED: usize = 500;
/// Starts the id of the row of a deleted file in a project tree.
pub(crate) const DELETED: &str = "git-deleted:";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    document: DocumentId,
    activation: u64,
    revision: u64,
    path: PathBuf,
}

#[derive(Clone, Default)]
struct Request {
    projects: Vec<PathBuf>,
    source: Option<(Source, ropey::Rope)>,
    saved: u64,
    activation: u64,
    /// The worktrees under review.
    reviews: BTreeMap<PathBuf, Wanted>,
    /// The number of the last write to an index.
    written: u64,
}

#[derive(Default, PartialEq, Eq)]
struct Repositories {
    /// The worktree of each project that was read.
    projects: BTreeMap<PathBuf, Result<Option<PathBuf>, String>>,
    worktrees: BTreeMap<PathBuf, Result<Status, String>>,
    /// What Git left to the user in each worktree.
    merges: BTreeMap<PathBuf, Result<Option<Arc<Merge>>, String>>,
    /// How the branch of each worktree differs from the remote one, or why it cannot
    /// be pushed.
    upstreams: BTreeMap<PathBuf, Result<Arc<Upstream>, &'static str>>,
}

impl Repositories {
    /// Reads the worktrees of `projects`, without the remote side of their branches.
    fn read(projects: &[PathBuf]) -> Self {
        Self::read_after(projects, None)
    }

    /// Reads the worktrees of `projects`, with the remote side as well if there is
    /// what was read `before`.
    fn read_after(projects: &[PathBuf], before: Option<&Self>) -> Self {
        let mut result = Self::default();
        for project in projects {
            let repository = repository::discover(project)
                .map_err(|error| format!("{error:?}"))
                .map(|repo| {
                    repo.map(|repo| {
                        let root = repo.workdir().expect("discovered worktree").to_owned();
                        result.worktrees.entry(root.clone()).or_insert_with(|| {
                            let status =
                                repository::status(&repo).map_err(|error| format!("{error:?}"));
                            let merge = merge::read(&repo, status.as_ref().ok());
                            let merge = merge.map(|merge| merge.map(Arc::new));
                            result.merges.insert(root.clone(), merge);
                            let upstream = before.and_then(|before| {
                                let known = before.upstreams.get(&root);
                                let known = known.and_then(|known| known.as_deref().ok());
                                // Nothing else depends on it, so an error is no matter.
                                Upstream::read(&repo, known).ok()
                            });
                            if let Some(upstream) = upstream {
                                let upstream = upstream.map(Arc::new);
                                result.upstreams.insert(root.clone(), upstream);
                            }
                            status
                        });
                        root
                    })
                });
            result.projects.insert(project.clone(), repository);
        }
        result
    }

    /// Returns no identities when the scan could not rule out more aliases.
    fn linked_files(
        &self,
        root: &Path,
    ) -> Option<Arc<[retrowork_platform::document_file::FileIdentity]>> {
        self.worktrees
            .get(root)?
            .as_ref()
            .ok()
            .filter(|status| !status.limited)
            .map(|status| status.linked_files.clone())
    }

    fn merge(&self, root: &Path) -> Option<&Arc<Merge>> {
        self.merges.get(root)?.as_ref().ok()?.as_ref()
    }

    fn upstream(&self, root: &Path) -> Option<&Arc<Upstream>> {
        self.upstreams.get(root)?.as_ref().ok()
    }

    /// The commit that is checked out in the worktree at `root`.
    fn checked_out(&self, root: &Path) -> Option<gix::ObjectId> {
        self.worktrees.get(root)?.as_ref().ok()?.commit
    }

    fn status_for_project(&self, project: &Path) -> Option<Result<&Status, &str>> {
        match self.projects.get(project)? {
            Ok(Some(root)) => self
                .worktrees
                .get(root)
                .map(|status| status.as_ref().map_err(String::as_str)),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        }
    }

    fn worktree_for_project(&self, project: &Path) -> Option<(&Path, &Status)> {
        let root = self.projects.get(project)?.as_ref().ok()?.as_ref()?;
        let status = self.worktrees.get(root)?.as_ref().ok()?;
        Some((root, status))
    }
}

#[derive(Default)]
struct ChangesSelection {
    /// The row the user chose last. It decides which worktree to commit.
    selected: Option<String>,
    collapsed: BTreeSet<String>,
    follow: follow::Follow,
}

type GutterResult = Result<Vec<(usize, Kind)>, String>;
type ReviewResult = Result<Snapshot, String>;

/// Owns a single worker and a latest-request mailbox. The UI publishes only
/// results for the current project set and the current document revision.
pub(crate) struct Git {
    workspace: Rc<ProjectWorkspace>,
    inbox: Inbox,
    worker: RefCell<Option<SyncSender<()>>>,
    request: Arc<Mutex<Request>>,
    repositories: RefCell<Arc<Repositories>>,
    selection: RefCell<ChangesSelection>,
    wishes: RefCell<changes::Wishes>,
    /// How many writes to an index have ended.
    written: Cell<u64>,
    source: RefCell<Option<Source>>,
    source_error: RefCell<Option<String>>,
    /// The file that each open document's marks are about.
    marked: RefCell<BTreeMap<DocumentId, PathBuf>>,
    /// The document with the newest marks, and the revision they were read for.
    compared: Cell<Option<(DocumentId, u64)>>,
    reviews: review::Reviews,
    ignores_whitespace: Setting<bool>,
    marks: Arc<Marks>,
    compare: compare::Compare,
    conflicts: conflicts::Conflicts,
    blame: blame::Blame,
    history: history::History,
    actions: actions::Actions,
    sync: sync::Sync,
    trials: trials::Trials,
}

impl Git {
    pub(crate) fn contribute(
        cx: &mut ActivationContext<'_>,
        workspace: Rc<ProjectWorkspace>,
    ) -> Result<Rc<Self>, ActivationError> {
        let reviewed = (workspace.local_state.as_ref()).map(|folder| folder.join("reviewed"));
        let ignores_whitespace = cx.setting(
            SettingDefinition::new(
                "review.ignore-white-space",
                false,
                "Leave out the changes of a review that are only in the white space of a line.",
            )
            .user_only(),
        )?;
        let git = Rc::new(Self {
            workspace,
            inbox: cx.inbox().clone(),
            worker: RefCell::default(),
            request: Arc::default(),
            repositories: RefCell::default(),
            selection: RefCell::default(),
            wishes: RefCell::default(),
            written: Cell::default(),
            source: RefCell::default(),
            source_error: RefCell::default(),
            marked: RefCell::default(),
            compared: Cell::default(),
            reviews: review::Reviews::default(),
            ignores_whitespace,
            marks: Arc::new(Marks::new(reviewed)),
            compare: compare::Compare::default(),
            conflicts: conflicts::Conflicts::default(),
            blame: blame::Blame::default(),
            history: history::History::default(),
            actions: actions::Actions::new(cx.inbox().clone()),
            sync: sync::Sync::default(),
            trials: trials::Trials::default(),
        });
        cx.provide(git.clone())?;
        cx.manage(git.clone());
        cx.observe_documents(git.clone());
        cx.menu(MenuId::literal(MENU_GIT), "Git", 170)?;
        git.contribute_changes(cx)?;
        git.contribute_review(cx)?;
        git.contribute_tests(cx)?;
        git.contribute_trials(cx)?;
        git.contribute_repeat(cx)?;
        git.contribute_compare(cx)?;
        git.contribute_conflicts(cx)?;
        git.contribute_blame(cx)?;
        git.contribute_history(cx)?;
        git.contribute_actions(cx)?;
        git.contribute_sync(cx)?;
        contribute_profile(cx)?;
        Ok(git)
    }

    /// Why there is no worktree to work with.
    fn no_worktree(&self) -> &'static str {
        let known = &self.repositories.borrow().projects;
        let projects = self.workspace.open_projects();
        if (projects.iter()).all(|project| known.contains_key(&project.root)) {
            "Open a project inside a Git worktree"
        } else {
            "Git is still reading the project"
        }
    }

    /// The service in a command that was asked for before.
    fn service(cx: &CommandContext<'_>) -> Result<Rc<Self>, CommandError> {
        (cx.services.get::<Self>()).ok_or_else(|| CommandError::failed("Git service unavailable"))
    }

    /// The branch of the active project, with any operation in progress and the
    /// number of commits to push and to pull. Limits, omitted filters and gutter
    /// errors are warnings with their explanation in the detail.
    fn status_label(&self) -> Option<StatusLabel> {
        let repos = self.repositories.borrow();
        let project = self.workspace.project();
        let status = project
            .as_ref()
            .and_then(|project| repos.status_for_project(&project.root));
        let gutter = self.source_error.borrow();
        let gutter = gutter.as_ref().map(|error| format!("Gutter: {error}"));
        let label = match status {
            Some(Ok(status)) => {
                let root = project
                    .as_ref()
                    .and_then(|project| repos.projects.get(&project.root)?.as_ref().ok()?.as_ref());
                let merge = root.and_then(|root| repos.merges.get(root));
                let (merge, operation) = match merge {
                    Some(Ok(Some(merge))) => (Some(&**merge), format!(" · {}", merge.label())),
                    Some(Err(_)) => (None, " · Repository state unavailable".to_owned()),
                    Some(Ok(None)) | None => (None, String::new()),
                };
                let shown = format!("{}{operation}", merge::branch_name(status, merge));
                let mut label = StatusLabel::new(format!("Git: {shown}"));
                label.parts = vec![StatusPart::icon("git-branch", shown, Tone::Muted)];
                let mut waiting = Vec::new();
                if let Some(upstream) = root.and_then(|root| repos.upstream(root)) {
                    let (push, pull) = (upstream.apart.here, upstream.apart.new.len());
                    for (icon, sign, count, what) in [
                        ("arrow-up", '\u{2191}', push, "push to"),
                        ("arrow-down", '\u{2193}', pull, "pull from"),
                    ] {
                        if count > 0 {
                            let shown = number(count);
                            label.text.push_str(&format!(" {sign}{shown}"));
                            (label.parts).push(StatusPart::icon(icon, shown, Tone::Muted));
                            let commits = commits(count);
                            waiting.push(format!("{commits} to {what} {}", upstream.label()));
                        }
                    }
                }
                let warnings = [
                    status.limited.then(|| "Status limit reached".to_owned()),
                    filter_warning(status),
                    gutter,
                ];
                let warnings = warnings.into_iter().flatten().collect::<Vec<_>>();
                if !warnings.is_empty() {
                    label.mark(Severity::Warning);
                }
                let changed = (!status.limited).then(|| match status.files.len() {
                    0 => "No changed files".to_owned(),
                    1 => "1 changed file".to_owned(),
                    count => format!("{count} changed files"),
                });
                let title = merge.map(|merge| merge.title.clone());
                let detail = title.into_iter().chain(changed).chain(waiting);
                let detail: Vec<_> = detail.chain(warnings).collect();
                label.detail = Some(detail.join("\n"));
                label
            }
            Some(Err(error)) => {
                let mut label = StatusLabel::new("Git: unavailable");
                label.parts = vec![StatusPart::text("Git unavailable")];
                label.detail = Some(error.to_string());
                label.severity = Some(Severity::Error);
                label
            }
            None => {
                let mut label = StatusLabel::new("Git gutter: unavailable");
                label.detail = Some(gutter?);
                label.severity = Some(Severity::Warning);
                label
            }
        };
        Some(label)
    }

    /// The files and folders of the project at `project` that Git ignores.
    pub(crate) fn ignored(&self, project: &Path) -> BTreeSet<PathBuf> {
        let repos = self.repositories.borrow();
        let Some((root, status)) = repos.worktree_for_project(project) else {
            return BTreeSet::new();
        };
        let ignored = status.files.iter().filter(|(_, file)| is_ignored(file));
        ignored.map(|(path, _)| root.join(path)).collect()
    }

    /// Labels visible paths and lists tracked deletions after their disk rows disappear.
    pub(crate) fn decorate(
        &self,
        project: &Path,
        generated: &[PathBuf],
        nodes: &mut Vec<TreeNode>,
    ) {
        let repos = self.repositories.borrow();
        let Some((root, status)) = repos.worktree_for_project(project) else {
            return;
        };
        let Some(prefix) = project.strip_prefix(root).ok() else {
            return;
        };
        fn decorate_node(status: &Status, prefix: &Path, node: &mut TreeNode) {
            if let Some(path) = navigation::file_id_path(&node.id) {
                let path = prefix.join(path);
                let ignored = || {
                    (path.ancestors().skip(1))
                        .any(|parent| status.files.get(parent).is_some_and(is_ignored))
                        .then_some(Kind::Ignored)
                };
                let kind = (status.files.get(&path))
                    .and_then(FileStatus::kind)
                    .or_else(ignored);
                let changed_below = || {
                    (status.files.range(path.clone()..))
                        .take_while(|(file, _)| file.starts_with(&path))
                        .any(|(_, file)| file.change().is_some())
                };
                node.mark = match kind {
                    Some(kind) => Some(kind.mark()),
                    None if node.is_folder && changed_below() => Some(CHANGED_BELOW),
                    None => None,
                };
            }
            for child in &mut node.children {
                decorate_node(status, prefix, child);
            }
        }
        for node in &mut *nodes {
            decorate_node(status, prefix, node);
        }
        let deleted = status.files.iter().filter_map(|(relative, file)| {
            let deleted = file.unstaged == Some(Kind::Deleted)
                || (file.staged == Some(Kind::Deleted) && file.unstaged.is_none());
            let path = relative.strip_prefix(prefix).ok()?;
            let id = format!("{DELETED}{}", navigation::file_id(path));
            deleted.then(|| TreeNode {
                mark: Some(Kind::Deleted.mark()),
                kind: Some(navigation::file_kind(generated, path)),
                ..TreeNode::leaf(id, path.display().to_string())
            })
        });
        nodes.extend(deleted.take(MAX_DELETED));
    }

    fn publish_gutter(&self, source: &Source, result: GutterResult, cx: &mut CommandContext<'_>) {
        if self.source.borrow().as_ref() != Some(source) {
            return;
        }
        let Some(session) = cx
            .shell
            .document(source.document)
            .and_then(|document| document.provider.session())
        else {
            return;
        };
        if session.revision() != source.revision {
            return;
        }
        *self.source_error.borrow_mut() = result.as_ref().err().cloned();
        self.compared.set(Some((source.document, source.revision)));
        Self::show_marks(
            source.document,
            source.revision,
            result.unwrap_or_default(),
            cx,
        );
    }

    /// Clears the active document's marks when they describe another file.
    /// Those of the same file stay: the platform moves them with each edit
    /// until new ones replace them.
    fn drop_unrelated_marks(&self, request: &Request, cx: &mut CommandContext<'_>) {
        let mut marked = self.marked.borrow_mut();
        marked.retain(|document, _| cx.shell.document(*document).is_some());
        let Some((source, _)) = &request.source else {
            return;
        };
        if marked
            .insert(source.document, source.path.clone())
            .is_some_and(|previous| previous != source.path)
        {
            let _ = cx.clear_gutter_marks(source.document);
        }
    }

    fn show_marks(
        document: DocumentId,
        revision: u64,
        marks: impl IntoIterator<Item = (usize, Kind)>,
        cx: &mut CommandContext<'_>,
    ) {
        let _ = cx.clear_gutter_marks(document);
        for (line, kind) in marks {
            let (tone, shape) = match kind {
                Kind::Added => (Tone::Success, GutterShape::Bar),
                Kind::Modified => (Tone::Info, GutterShape::Bar),
                Kind::Deleted => (Tone::Error, GutterShape::Gap),
                _ => continue,
            };
            let mark = GutterMark {
                line,
                kind: review::mark_kind(kind),
                description: format!("{}, not staged", kind.label()),
                shape,
            };
            if cx
                .set_gutter_mark_with_tone(document, revision, mark, tone)
                .is_err()
            {
                break;
            }
        }
    }

    /// Counts a write to an index, so that what was read before it is not
    /// taken for its result.
    fn count_write(&self) -> u64 {
        let number = self.written.get() + 1;
        self.written.set(number);
        self.request.lock().expect("Git request").written = number;
        number
    }

    fn wake(&self, cx: &mut CommandContext<'_>) {
        let mut worker = self.worker.borrow_mut();
        if worker.is_none() {
            let (send, receive) = mpsc::sync_channel(1);
            let request = self.request.clone();
            let (inbox, marks) = (self.inbox.clone(), self.marks.clone());
            match thread::Builder::new()
                .name("retrowork-git".into())
                .spawn(move || run(request, receive, &inbox, &marks))
            {
                Ok(_) => *worker = Some(send),
                Err(error) => {
                    cx.shell
                        .report_failure(format!("Git worker could not start: {error}"));
                    return;
                }
            }
        }
        if let Some(worker) = worker.as_ref() {
            // A queued wake already covers the most recent request.
            let _ = worker.try_send(());
        }
    }
}

impl DocumentObserver for Git {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        // A file that a task or a write waits for may have been saved.
        self.start_waiting(cx);
        self.write_next(cx);
        self.follow_line(cx);
        self.follow_history(cx);
        self.follow_conflicts(cx);
        let projects: Vec<_> = self
            .workspace
            .open_projects()
            .into_iter()
            .map(|project| project.root)
            .collect();
        let reviews = self.wanted_reviews(cx);
        let mut request = self.request.lock().expect("Git request");
        let reviews_changed = request.reviews != reviews;
        self.follow_document(cx.shell);
        let active = cx.shell.active_document().and_then(|document| {
            Some((
                document.id,
                document.backing_file()?,
                document.provider.session()?,
            ))
        });
        let mut current = self.source.borrow_mut();
        let source_changed = match (&*current, &active) {
            (Some(old), Some((id, path, session))) => {
                old.document != *id || old.path != *path || old.revision != session.revision()
            }
            (None, None) => false,
            _ => true,
        };
        if request.projects == projects && !source_changed && !reviews_changed {
            return;
        }
        if source_changed {
            *self.source_error.borrow_mut() = None;
            request.activation += 1;
            request.source = active.map(|(document, path, session)| {
                (
                    Source {
                        document,
                        activation: request.activation,
                        revision: session.revision(),
                        path: path.to_owned(),
                    },
                    session.text(),
                )
            });
            *current = request.source.as_ref().map(|(source, _)| source.clone());
        }
        self.drop_unrelated_marks(&request, cx);
        request.projects = projects;
        request.reviews = reviews;
        drop(request);
        self.wake(cx);
    }

    fn document_saved(&self, _: &Path, cx: &mut CommandContext<'_>) {
        self.request.lock().expect("Git request").saved += 1;
        self.wake(cx);
    }
}

/// Debounces input into a single latest request. Polling also sees Git metadata
/// outside the project watcher, including linked worktree and common refs.
fn run(request: Arc<Mutex<Request>>, wake: Receiver<()>, inbox: &Inbox, marks: &Marks) {
    let mut last = Request::default();
    let mut repositories = Arc::new(Repositories::default());
    let mut published = false;
    let mut last_gutter: Option<(Source, GutterResult)> = None;
    let mut next_poll = Instant::now();
    let mut readers: BTreeMap<PathBuf, (Reader, Option<ReviewResult>)> = BTreeMap::new();
    loop {
        let is_idle = last.projects.is_empty() && last.reviews.is_empty() && last.source.is_none();
        let wait = if is_idle {
            wake.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            wake.recv_timeout(next_poll.saturating_duration_since(Instant::now()))
        };
        match wait {
            Ok(()) => {
                thread::sleep(DEBOUNCE);
                if matches!(wake.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if let Err(error) = marks.save() {
            let _ = inbox.post_blocking(Box::new(move |cx| {
                let message = format!("Cannot store what was reviewed: {error}");
                cx.shell.report_failure(message);
            }));
        }
        let current = request.lock().expect("Git request").clone();
        let poll = Instant::now() >= next_poll || current.saved != last.saved;
        if poll
            || current.source.as_ref().map(|(source, _)| source)
                != last.source.as_ref().map(|(source, _)| source)
        {
            let gutter = current.source.as_ref().map(|(source, text)| {
                let result = if text.len() > repository::MAX_TEXT_BYTES {
                    Ok(Vec::new())
                } else {
                    repository::gutter(&source.path, &text.to_string(), MAX_GUTTER_MARKS)
                        .map_err(|error| format!("{error:?}"))
                };
                (source.clone(), result)
            });
            if last_gutter != gutter {
                last_gutter.clone_from(&gutter);
                if let Some((source, result)) = gutter
                    && inbox
                        .post_blocking(Box::new(move |cx| {
                            if let Some(git) = cx.services.get::<Git>() {
                                git.publish_gutter(&source, result, cx);
                            }
                        }))
                        .is_err()
                {
                    return;
                }
            }
        }
        if poll || current.projects != last.projects {
            let fresh = Repositories::read_after(&current.projects, Some(&repositories));
            let fresh = Arc::new(fresh);
            next_poll = Instant::now() + POLL;
            if repositories != fresh
                || (published && current.projects != last.projects)
                || current.written != last.written
            {
                published = true;
                repositories = fresh.clone();
                let projects = current.projects.clone();
                let written = current.written;
                if inbox
                    .post_blocking(Box::new(move |cx| {
                        if let Some(git) = cx.services.get::<Git>()
                            && git.request.lock().expect("Git request").projects == projects
                        {
                            git.retain_commit_drafts(&fresh);
                            *git.repositories.borrow_mut() = fresh;
                            git.wishes.borrow_mut().settled(written);
                        }
                    }))
                    .is_err()
                {
                    return;
                }
            }
        }
        if poll || current.projects != last.projects || current.reviews != last.reviews {
            readers.retain(|root, _| current.reviews.contains_key(root));
            // A review also works in a worktree without an open project.
            let others: Vec<_> = (current.reviews.keys())
                .filter(|root| !repositories.worktrees.contains_key(*root))
                .cloned()
                .collect();
            let others = Repositories::read(&others);
            let state_of = |root| {
                let known = repositories.worktrees.contains_key(root);
                let read = if known { &*repositories } else { &others };
                (read.worktrees.get(root), read.merge(root))
            };
            let mut fresh = Vec::new();
            for (root, wanted) in &current.reviews {
                let (reader, known) = readers.entry(root.clone()).or_default();
                let (status, merge) = state_of(root);
                let result = match status {
                    Some(Ok(status)) => reader.read(root, status, merge, wanted, marks),
                    Some(Err(error)) => Err(error.clone()),
                    None => Err("There is no Git worktree here any more".into()),
                };
                if known.as_ref() != Some(&result) || current.written != last.written {
                    *known = Some(result.clone());
                    fresh.push((root.clone(), result));
                }
            }
            let written = current.written;
            if !fresh.is_empty()
                && inbox
                    .post_blocking(Box::new(move |cx| {
                        if let Some(git) = cx.services.get::<Git>() {
                            git.publish_reviews(written, fresh);
                        }
                    }))
                    .is_err()
            {
                return;
            }
        }
        last = current;
    }
}

/// The mark of a folder with changed files, which leads the eye to them.
const CHANGED_BELOW: RowMark = RowMark {
    meaning: "",
    sign: "•",
    tone: Tone::Info,
};

fn is_ignored(file: &FileStatus) -> bool {
    file.unstaged == Some(Kind::Ignored)
}

fn filter_warning(status: &Status) -> Option<String> {
    (status.skipped_filters != 0).then(|| {
        format!(
            "Content status omitted for {} paths requiring external Git filters",
            status.skipped_filters
        )
    })
}

/// Checks that `path` names a regular file without following links. Returns
/// `None` when the file is missing.
fn working_file(path: &Path) -> Result<Option<PathBuf>, CommandError> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(CommandError::failed(format!(
                "Cannot open {}: {error}",
                path.display()
            )));
        }
    };
    let link_error = || CommandError::failed("Symbolic links cannot be opened from Git Changes");
    if metadata.is_symlink() {
        return Err(link_error());
    }
    if !metadata.is_file() {
        return Err(CommandError::failed(
            "This change has no regular working file to open",
        ));
    }
    let resolved = path.canonicalize().map_err(|error| {
        CommandError::failed(format!("Cannot open {}: {error}", path.display()))
    })?;
    if resolved != path {
        return Err(link_error());
    }
    Ok(Some(resolved))
}

/// Queues a checked open without following links. Returns false when the file is missing.
fn open_working_file(shell: &mut Shell, path: &Path) -> Result<bool, CommandError> {
    let Some(resolved) = working_file(path)? else {
        return Ok(false);
    };
    shell.open_document_at_checked_path(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        &resolved,
        retrowork_editor::open_event(),
    )?;
    Ok(true)
}

/// Finds the project of a deleted row so its context actions use that project.
pub(crate) fn deleted_project(id: &str) -> Option<&str> {
    let (project, row) = id.split_once('/')?;
    row.starts_with(DELETED).then_some(project)
}

/// The project of a deleted row and the path of the file in it.
pub(crate) fn deleted_file(id: &str) -> Option<(&str, PathBuf)> {
    let (project, row) = id.split_once('/')?;
    let path = navigation::file_id_path(row.strip_prefix(DELETED)?)?;
    Some((project, path.into_owned()))
}

/// Registers the Git buttons and the profile for looking through changes and
/// committing them: the list of changes beside the documents, which get the
/// room of the bottom dock.
fn contribute_profile(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    const BUTTONS: &str = "git";
    cx.toolbar_group(BUTTONS, "Git", 40, false)?;
    let buttons = [
        ("git.commit", "Commit…", "git-commit-horizontal"),
        ("git.pull", "Pull", "arrow-down-to-line"),
        ("git.push", "Push", "arrow-up-from-line"),
        ("git.switch-branch", "Switch Branch…", "git-branch"),
        ("git.show-blame", "Git Blame", "user-round-search"),
        ("git.show-history", "Git History", "git-graph"),
    ];
    cx.toolbar_buttons(BUTTONS, 410, &buttons)?;
    cx.profile(
        ProfileSpec::new("git", "Git", 20)
            .view(ViewId::literal(VIEW), ViewLocation::Left)
            .hide(ViewLocation::Bottom)
            .buttons(BUTTONS),
    )
}

#[cfg(test)]
mod tests {
    use retrowork_host::files::Guarded;
    use retrowork_platform::{Platform, ViewTarget};

    use super::*;
    use crate::git::repository::tests::{git, init};

    pub(super) fn platform() -> Platform {
        Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .build()
    }

    /// The rows of the Changes view.
    pub(super) fn changes_rows(platform: &Platform) -> TreeModel {
        match platform.view_content(&ViewId::literal(VIEW)) {
            Some(ViewContent::Tree(tree)) => tree,
            _ => panic!("Changes must be a tree"),
        }
    }

    #[track_caller]
    pub(super) fn await_git(platform: &mut Platform, mut ready: impl FnMut(&Platform) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready(platform) {
            platform.pump();
            assert!(
                Instant::now() < deadline,
                "Git status: {}",
                platform.shell().status()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits until a question is open.
    pub(super) fn question(platform: &mut Platform) -> retrowork_platform::Confirmation {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            platform.pump();
            if let Some(question) = platform.shell_mut().take_confirmation() {
                return question;
            }
            let status = platform.shell().status();
            assert!(Instant::now() < deadline, "no question: {status}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn open_session(
        platform: &mut Platform,
        path: &Path,
    ) -> (
        DocumentId,
        retrowork_platform::document_session::DocumentSession,
    ) {
        retrowork_editor::open_source_file(platform.shell_mut(), path);
        platform.flush_requests().unwrap();
        await_git(platform, |platform| {
            platform
                .shell()
                .active_document()
                .and_then(|document| document.provider.session())
                .is_some()
        });
        let document = platform.shell().active_document().unwrap();
        (document.id, document.provider.session().unwrap())
    }

    pub(super) fn send(platform: &mut Platform, event: ViewEvent) -> Result<(), CommandError> {
        platform.view_event(&ViewTarget::View(ViewId::literal(VIEW)), event)
    }

    pub(super) fn select_file(platform: &mut Platform, root: &Path, path: &Path) {
        let service = platform.services().get::<Git>().unwrap();
        *service.repositories.borrow_mut() = Arc::new(Repositories::read(&[root.to_owned()]));
        let row = changes::change_row_id(root, path);
        send(platform, ViewEvent::TreeSelect(row)).unwrap();
    }

    #[test]
    fn nested_project_keeps_the_generated_kind_after_git_reports_deletion() {
        use config::{Group, LogicalRoot, ProjectConfig};
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let project = root.join("nested");
        let relative = "generated/model.rs";
        let path = project.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        ProjectConfig::new(
            "nested".into(),
            "projects.files".into(),
            vec![LogicalRoot {
                group: Group::Generated,
                path: "generated".into(),
            }],
        )
        .create(&project)
        .unwrap();
        fs::write(&path, "baseline\n").unwrap();
        init(&root);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Track generated source"]);

        let mut platform = platform();
        platform
            .execute(
                &CommandId::literal(COMMAND_OPEN),
                Some(&serde_json::json!({ "directory": project })),
            )
            .unwrap();
        let service = platform.services().get::<Git>().unwrap();
        await_git(&mut platform, |_| service.workspace.project().is_some());
        let reason = |platform: &Platform| {
            platform.command_disabled_reason(&CommandId::literal("git.review"), None)
        };
        *service.repositories.borrow_mut() = Arc::default();
        let reading = "Git is still reading the project";
        assert_eq!(reason(&platform).as_deref(), Some(reading));
        assert_eq!(changes_rows(&platform).empty_hint, reading);

        let change = |platform: &Platform, view, label: &str, status: &str| {
            let ViewContent::Tree(tree) = platform.view_content(&ViewId::literal(view)).unwrap()
            else {
                panic!("expected a tree")
            };
            assert!(tree.visible().iter().any(|(_, row)| {
                row.display_label() == format!("{label} {status}")
                    && row.kind == Some(RowKind::GeneratedSource)
            }));
        };

        fs::write(&path, "changed\n").unwrap();
        *service.repositories.borrow_mut() =
            Arc::new(Repositories::read(std::slice::from_ref(&project)));
        change(&platform, VIEW, "nested/generated/model.rs", "[Modified]");
        assert_eq!(reason(&platform), None);

        fs::remove_file(&path).unwrap();
        *service.repositories.borrow_mut() = Arc::new(Repositories::read(&[project]));
        change(&platform, VIEW, "nested/generated/model.rs", "[Deleted]");
        change(&platform, VIEW_TREE, relative, "[Deleted]");
    }

    #[test]
    fn the_change_of_the_active_file_is_highlighted_and_the_commit_worktree_stays() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let roots = ["first", "second"].map(|name| {
            let root = dir.path().canonicalize().unwrap().join(name);
            fs::create_dir(&root).unwrap();
            init(&root);
            for name in ["clean.txt", "same.txt", "both.txt"] {
                fs::write(root.join(name), "saved\n").unwrap();
            }
            git(&root, &["add", "."]);
            git(&root, &["commit", "-m", "Track files"]);
            fs::write(root.join("both.txt"), "staged\n").unwrap();
            git(&root, &["add", "."]);
            fs::write(root.join("both.txt"), "changed\n").unwrap();
            fs::write(root.join("same.txt"), "changed\n").unwrap();
            root
        });
        let [first, second] = &roots;
        let row = |root: &Path, name: &str| changes::change_row_id(root, Path::new(name));
        let mut platform = platform();
        let service = platform.services().get::<Git>().unwrap();
        *service.repositories.borrow_mut() = Arc::new(Repositories::read(&roots));
        platform.shell_mut().show_view(ViewId::literal(VIEW));
        platform.flush_requests().unwrap();
        // The row shown as selected. It is visible, and the worktree to commit
        // stays the one the user chose below.
        let highlighted = |platform: &Platform| {
            let tree = changes_rows(platform);
            let caption = tree.input.as_ref().unwrap().caption.as_deref();
            assert_eq!(caption, Some("Commit to first"));
            let selected = tree.selected.clone()?;
            assert!(tree.visible().iter().any(|(_, row)| row.id == selected));
            Some(selected)
        };

        let worktree = changes::worktree_row_id(first);
        send(&mut platform, ViewEvent::TreeToggle(worktree.clone())).unwrap();
        assert_eq!(highlighted(&platform), Some(worktree));
        // A folded worktree opens for the change of the active file.
        for (root, name, changed) in [
            (first, "same.txt", true),
            (second, "same.txt", true),
            (second, "clean.txt", false),
            (first, "both.txt", true),
        ] {
            open_session(&mut platform, &root.join(name));
            assert_eq!(
                highlighted(&platform),
                changed.then(|| row(root, name)),
                "{name}"
            );
        }

        // File actions apply to the change that is highlighted.
        open_session(&mut platform, &second.join("same.txt"));
        platform
            .execute(&CommandId::literal("git.stage-file"), None)
            .unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Staged file")
        });
        let status = Repositories::read(&roots);
        let staged = |root: &PathBuf| {
            let status = status.worktrees[root].as_ref().unwrap();
            status.files[Path::new("same.txt")].staged.is_some()
        };
        assert!(staged(second) && !staged(first));
    }

    #[test]
    fn marks_wait_for_the_next_comparison_and_follow_staging_in_the_background() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init(&root);
        for name in ["note.txt", "other.txt"] {
            fs::write(root.join(name), "one\ntwo\n").unwrap();
        }
        git(&root, &["add", "."]);
        fs::write(root.join("note.txt"), "one\nchanged\n").unwrap();
        let mut platform = platform();
        let (note, session) = open_session(&mut platform, &root.join("note.txt"));
        let lines = || -> Vec<usize> {
            (session.gutter_marks().iter())
                .map(|item| item.mark.line)
                .collect()
        };
        await_git(&mut platform, |_| lines() == [2]);

        platform
            .source_edits(
                note,
                &[retrowork_platform::document_session::SourceEdit {
                    old_range: 0..0,
                    new_end: 4,
                    text: ropey::Rope::from("new\none\nchanged\n"),
                }],
            )
            .unwrap();
        assert_eq!(lines(), [3], "the edit moves the mark and hides nothing");
        await_git(&mut platform, |_| lines() == [1, 3]);

        // Unsaved text equal to the index has no marks when the tab returns.
        open_session(&mut platform, &root.join("other.txt"));
        assert_eq!(lines(), [1, 3]);
        fs::write(root.join("note.txt"), "new\none\nchanged\n").unwrap();
        git(&root, &["add", "note.txt"]);
        platform.activate_document(note);
        await_git(&mut platform, |_| lines().is_empty());
    }

    #[test]
    fn confirmed_discard_keeps_the_editor_read_only_until_completion_and_allows_retry() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let relative = Path::new("note.txt");
        let path = root.join(relative);
        init(&root);
        fs::write(&path, "saved\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        fs::write(&path, "changed\n").unwrap();
        let mut platform = platform();
        let (document, session) = open_session(&mut platform, &path);

        let ask = |platform: &mut Platform| {
            select_file(platform, &root, relative);
            platform
                .execute(&CommandId::literal("git.discard-file"), None)
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                platform.pump();
                if let Some(question) = platform.shell_mut().take_confirmation() {
                    assert!(question.question().detail.contains("note.txt"));
                    return question;
                }
                assert!(
                    Instant::now() < deadline,
                    "discard confirmation never opened"
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        let attempt_edit = |platform: &mut Platform| {
            let original = session.text();
            let draft = ropey::Rope::from("typed during discard\n");
            assert!(session.edits_protected());
            platform
                .source_edits(
                    document,
                    &[retrowork_platform::document_session::SourceEdit {
                        old_range: 0..original.len(),
                        new_end: draft.len(),
                        text: draft,
                    }],
                )
                .unwrap();
            assert_eq!(session.text(), original);
            assert!(!session.status().dirty);
            assert!(
                session
                    .replace(session.revision(), "tool edit".into(), None)
                    .is_err()
            );
        };

        let first = ask(&mut platform);
        fs::write(&path, "external\n").unwrap();
        platform.answer_confirmation(&first, true);
        attempt_edit(&mut platform);
        await_git(&mut platform, |platform| {
            platform
                .shell()
                .output()
                .lines()
                .iter()
                .any(|line| line.text.contains("changed in the meantime"))
        });
        assert!(!session.edits_protected());
        assert_eq!(fs::read_to_string(&path).unwrap(), "external\n");
        await_git(&mut platform, |platform| {
            platform.document_content(document);
            session.text() == "external\n"
        });

        let retry = ask(&mut platform);
        platform.answer_confirmation(&retry, true);
        attempt_edit(&mut platform);
        await_git(&mut platform, |platform| {
            platform.document_content(document);
            !session.edits_protected() && session.text() == "saved\n"
        });
        assert_eq!(fs::read_to_string(&path).unwrap(), "saved\n");
        session.edit("new draft\n".into());
        assert!(session.status().dirty);
    }

    #[test]
    fn discard_refuses_a_changed_submodule_before_confirmation() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let remote = dir.path().join("remote");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&remote).unwrap();
        init(&remote);
        fs::write(remote.join("file"), "base\n").unwrap();
        git(&remote, &["add", "."]);
        git(&remote, &["commit", "-m", "Base"]);
        init(&root);
        git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                remote.to_str().unwrap(),
                "module",
            ],
        );
        let module = root.join("module");
        fs::write(module.join("file"), "next\n").unwrap();
        git(&module, &["commit", "-am", "Next"]);
        let mut platform = platform();
        select_file(&mut platform, &root, Path::new("module"));
        let error = platform
            .execute(&CommandId::literal("git.discard-file"), None)
            .unwrap_err();
        assert!(error.to_string().contains("directory or submodule"));
        assert!(platform.shell_mut().take_confirmation().is_none());
    }

    #[test]
    fn staging_and_commit_warn_about_an_unsaved_hard_link_outside_the_worktree() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let root = parent.join("repo");
        fs::create_dir(&root).unwrap();
        let relative = Path::new("note.txt");
        let path = root.join(relative);
        let alias = parent.join("alias.txt");
        init(&root);
        git(&root, &["config", "user.name", "Fixture"]);
        git(&root, &["config", "user.email", "fixture@example.invalid"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        git(&root, &["config", "core.hooksPath", ".git/hooks"]);
        fs::write(&path, "base\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        fs::write(&path, "saved change\n").unwrap();
        fs::hard_link(&path, &alias).unwrap();

        let mut platform = platform();
        let (_, session) = open_session(&mut platform, &alias);
        session.edit("unsaved draft\n".into());
        select_file(&mut platform, &root, relative);
        platform
            .execute(&CommandId::literal("git.stage-file"), None)
            .unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Staged file.")
        });
        assert!(platform.shell().status().contains("alias.txt"));
        select_file(&mut platform, &root, relative);
        assert_eq!(changes_rows(&platform).input.unwrap().caption, None);
        let message = ViewEvent::InputSubmitted("Saved snapshot".into());
        send(&mut platform, message).unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Created commit.")
        });
        assert!(platform.shell().status().contains("alias.txt"));
        let saved = std::process::Command::new("git")
            .current_dir(&root)
            .args(["show", "HEAD:note.txt"])
            .output()
            .unwrap();
        assert!(saved.status.success());
        assert_eq!(saved.stdout, b"saved change\n");
        assert_eq!(fs::read_to_string(&alias).unwrap(), "saved change\n");
        assert_eq!(session.text(), "unsaved draft\n");

        // The repository path has no status row after commit, but the external
        // alias still contains unsaved text that a message-only amend excludes.
        let status = repository::tests::snapshot(&root);
        assert!(!status.files.contains_key(relative));
        select_file(&mut platform, &root, relative);
        changes_rows(&platform);
        let amend = ViewEvent::InputAction {
            action: "amend".into(),
            text: "Amended message".into(),
        };
        send(&mut platform, amend).unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Amended commit.")
        });
        assert!(platform.shell().status().contains("alias.txt"));
        assert_eq!(fs::read_to_string(&alias).unwrap(), "saved change\n");
        assert_eq!(session.text(), "unsaved draft\n");
    }

    #[test]
    fn configured_index_hook_runs_once_after_publication_and_streams_diagnostics() {
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init(&root);
        let relative = Path::new("note.txt");
        fs::write(root.join(relative), "base\n").unwrap();
        git(&root, &["add", "."]);
        fs::write(root.join(relative), "published\n").unwrap();
        git(&root, &["config", "core.hooksPath", ".git/hooks"]);
        fs::write(root.join(".git/observer.sh"),
            "unset GIT_INDEX_FILE\ngit show :note.txt >> .git/observed\nprintf 'hook started\\n' >&2\nsleep 11\nprintf 'hook finished\\n' >&2\n").unwrap();
        git(
            &root,
            &["config", "hook.observer.event", "post-index-change"],
        );
        git(
            &root,
            &["config", "hook.observer.command", "sh .git/observer.sh"],
        );

        let mut platform = platform();
        select_file(&mut platform, &root, relative);
        platform
            .execute(&CommandId::literal("git.stage-file"), None)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !platform.shell().status().starts_with("Staged file") {
            platform.pump();
            assert!(
                Instant::now() < deadline,
                "Git status: {}",
                platform.shell().status()
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            fs::read(root.join(".git/observed")).unwrap(),
            b"published\n"
        );
        let output = platform.shell().output().lines();
        assert!(output.iter().any(|line| line.text == "hook started"));
        assert!(output.iter().any(|line| line.text == "hook finished"));
    }

    #[test]
    fn limited_status_amend_warns_about_an_unsaved_external_alias() {
        use std::fs;

        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let root = parent.join("repo");
        fs::create_dir(&root).unwrap();
        init(&root);
        git(&root, &["config", "user.name", "Fixture"]);
        git(&root, &["config", "user.email", "fixture@example.invalid"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        git(&root, &["config", "core.hooksPath", ".git/hooks"]);
        let relative = Path::new("note.txt");
        let path = root.join(relative);
        let alias = parent.join("alias.txt");
        fs::write(&path, "saved\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        git(&root, &["update-index", "--split-index"]);
        assert!(repository::tests::snapshot(&root).limited);
        fs::hard_link(&path, &alias).unwrap();

        let mut platform = platform();
        let (_, session) = open_session(&mut platform, &alias);
        session.edit("unsaved alias draft\n".into());
        select_file(&mut platform, &root, relative);
        changes_rows(&platform);
        let amend = ViewEvent::InputAction {
            action: "amend".into(),
            text: "Amended message".into(),
        };
        send(&mut platform, amend).unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Amended commit.")
        });
        assert!(platform.shell().status().contains("alias.txt"));
        assert_eq!(fs::read_to_string(&alias).unwrap(), "saved\n");
        assert_eq!(session.text(), "unsaved alias draft\n");
    }

    #[test]
    fn gitoxide_index_override_does_not_change_the_displayed_or_committed_index() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init(&root);
        git(&root, &["config", "user.name", "Fixture"]);
        git(&root, &["config", "user.email", "fixture@example.invalid"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        git(&root, &["config", "core.hooksPath", ".git/hooks"]);
        let path = root.join("note.txt");
        fs::write(&path, "base\n").unwrap();
        fs::write(root.join("other.txt"), "base\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        let alternate = root.join(".git/alternate-index");
        fs::copy(root.join(".git/index"), &alternate).unwrap();
        fs::write(root.join("other.txt"), "alternate only\n").unwrap();
        let command = |args: &[&str], index: Option<&Path>| {
            let mut git = std::process::Command::new("git");
            git.current_dir(&root)
                .env_remove("GIT_INDEX_FILE")
                .args(args);
            if let Some(index) = index {
                git.env("GIT_INDEX_FILE", index);
            }
            let output = git.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        command(&["add", "other.txt"], Some(&alternate));
        git(
            &root,
            &[
                "config",
                "gitoxide.core.indexFile",
                alternate.to_str().unwrap(),
            ],
        );
        let repo = gix::open(&root).unwrap();
        assert_eq!(repo.index_path(), alternate);
        fs::write(&path, "selected\n").unwrap();

        let mut platform = platform();
        let relative = Path::new("note.txt");
        select_file(&mut platform, &root, relative);
        platform
            .execute(&CommandId::literal("git.stage-file"), None)
            .unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Staged file")
        });
        assert_eq!(command(&["show", ":note.txt"], None), b"selected\n");
        assert_eq!(command(&["show", ":note.txt"], Some(&alternate)), b"base\n");

        // Discarding undoes the staged part of the change too.
        fs::write(&path, "unstaged\n").unwrap();
        select_file(&mut platform, &root, relative);
        platform
            .execute(&CommandId::literal("git.discard-file"), None)
            .unwrap();
        let mut question = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while question.is_none() && Instant::now() < deadline {
            platform.pump();
            question = platform.shell_mut().take_confirmation();
            thread::sleep(Duration::from_millis(5));
        }
        platform.answer_confirmation(&question.expect("discard confirmation"), true);
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Discarded file")
        });
        assert_eq!(fs::read(&path).unwrap(), b"base\n");
        assert_eq!(command(&["show", ":note.txt"], None), b"base\n");

        fs::write(&path, "selected\n").unwrap();
        git(&root, &["add", "note.txt"]);
        select_file(&mut platform, &root, relative);
        changes_rows(&platform);
        let message = ViewEvent::InputSubmitted("Selected only".into());
        send(&mut platform, message).unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Created commit")
        });
        assert_eq!(command(&["show", "HEAD:note.txt"], None), b"selected\n");
        assert_eq!(command(&["show", "HEAD:other.txt"], None), b"base\n");
        assert_eq!(
            command(&["show", ":other.txt"], Some(&alternate)),
            b"alternate only\n"
        );
    }

    #[test]
    fn ordinary_shutdown_waits_for_a_staging_filter_and_releases_the_real_index() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init(&root);
        fs::write(root.join("note.txt"), "staged on exit\n").unwrap();
        let mut platform = platform();
        select_file(&mut platform, &root, Path::new("note.txt"));
        fs::write(root.join(".gitattributes"), "note.txt filter=pause\n").unwrap();
        fs::write(root.join(".git/filter.sh"),
            "touch .git/filter-running\nn=0\nwhile test \"$n\" -lt 200; do\n  if test -e .git/release-filter; then cat; exit; fi\n  n=$((n + 1))\n  sleep .02\ndone\nexit 1\n").unwrap();
        git(
            &root,
            &["config", "filter.pause.clean", "sh .git/filter.sh"],
        );
        git(&root, &["config", "filter.pause.required", "true"]);
        platform
            .execute(&CommandId::literal("git.stage-file"), None)
            .unwrap();
        await_git(&mut platform, |_| {
            root.join(".git/filter-running").is_file()
        });
        let lock = root.join(".git/index.lock");
        assert!(lock.is_file());
        let shutdown = platform
            .begin_shutdown()
            .expect("in-flight worker is registered");
        let waiter = thread::spawn(move || shutdown.shutdown(Duration::from_secs(1)));
        assert!(!waiter.is_finished());
        fs::write(root.join(".git/release-filter"), "").unwrap();
        waiter.join().unwrap().unwrap();
        assert!(!lock.exists());
        fs::write(root.join("after.txt"), "next write\n").unwrap();
        git(&root, &["add", "after.txt"]);
        let names = std::process::Command::new("git")
            .current_dir(&root)
            .args(["ls-files"])
            .output()
            .unwrap();
        assert_eq!(names.stdout, b"after.txt\nnote.txt\n");
    }

    #[test]
    fn signing_failure_preserves_head_index_and_draft_for_retry() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        init(&root);
        git(&root, &["config", "core.hooksPath", ".git/hooks"]);
        git(&root, &["config", "user.name", "Fixture"]);
        git(&root, &["config", "user.email", "fixture@example.invalid"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        let path = root.join("source.txt");
        std::fs::write(&path, "base\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        let history = root.join(".git/logs/HEAD");
        let before = std::fs::read_to_string(&history).unwrap();
        std::fs::write(&path, "staged\n").unwrap();
        git(&root, &["add", "source.txt"]);
        let git_read = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success());
            output.stdout
        };
        let staged = git_read(&["ls-files", "--stage"]);
        std::fs::write(&path, "working\n").unwrap();
        let signer = root.join(".git/sign");
        std::fs::write(
            &signer,
            "#!/bin/sh\necho 'fixture signer rejected the key' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&signer, std::fs::Permissions::from_mode(0o700)).unwrap();
        git(&root, &["config", "gpg.program", signer.to_str().unwrap()]);
        git(&root, &["config", "gpg.format", "openpgp"]);
        git(&root, &["config", "commit.gpgsign", "true"]);

        let mut platform = platform();
        let service = platform.services().get::<Git>().unwrap();
        *service.repositories.borrow_mut() =
            Arc::new(Repositories::read(std::slice::from_ref(&root)));
        let row = changes::change_row_id(&root, Path::new("source.txt"));
        send(&mut platform, ViewEvent::TreeSelect(row)).unwrap();
        changes_rows(&platform);
        let submit = |platform: &mut Platform| {
            let commit = ViewEvent::InputAction {
                action: "commit".into(),
                text: "Keep staged snapshot".into(),
            };
            send(platform, commit).unwrap();
        };
        let wait = |platform: &mut Platform, expected: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !platform.shell().status().contains(expected) {
                platform.pump();
                assert!(
                    Instant::now() < deadline,
                    "Git status: {}",
                    platform.shell().status()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        submit(&mut platform);
        wait(&mut platform, "Git commit failed");
        assert!(
            platform
                .shell()
                .output()
                .lines()
                .iter()
                .any(|line| line.text.contains("fixture signer rejected the key"))
        );
        assert_eq!(std::fs::read_to_string(&history).unwrap(), before);
        assert_eq!(git_read(&["ls-files", "--stage"]), staged);
        let input = changes_rows(&platform).input.unwrap();
        assert_eq!(input.initial_text, "Keep staged snapshot");

        git(&root, &["config", "commit.gpgsign", "false"]);
        submit(&mut platform);
        wait(&mut platform, "Created commit");
        assert!(
            std::fs::read_to_string(history)
                .unwrap()
                .contains("commit: Keep staged snapshot")
        );
        assert_eq!(git_read(&["show", "HEAD:source.txt"]), b"staged\n");
        assert_eq!(std::fs::read(path).unwrap(), b"working\n");
    }

    #[test]
    fn opening_a_change_refuses_a_link_to_an_external_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("project");
        let target = root.with_file_name("outside.txt");
        let link = root.join("link.txt");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(&target, "outside\n").unwrap();
        init(&root);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        git(&root, &["add", "link.txt"]);

        let mut platform = platform();
        let git = platform.services().get::<Git>().unwrap();
        *git.repositories.borrow_mut() = Arc::new(Repositories::read(std::slice::from_ref(&root)));
        let row = changes::change_row_id(&root, Path::new("link.txt"));
        let open = |platform: &mut Platform| {
            send(platform, ViewEvent::TreeSelect(row.clone()))?;
            platform.execute(&CommandId::literal("git.open-file"), None)
        };
        let error = open(&mut platform).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Symbolic links cannot be opened")
        );
        assert!(platform.shell().documents().is_empty());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside\n");

        // A replacement is checked again when the user tries the same row again.
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "local\n").unwrap();
        open(&mut platform).unwrap();
        let document = platform.shell().active_document().unwrap();
        assert_eq!(document.resource, link.to_str().unwrap());
    }

    #[test]
    fn a_file_that_is_replaced_by_a_link_while_it_opens_is_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (project, outside) = (root.join("project"), root.join("outside"));
        let parked = root.join("parked");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let (file, target) = (project.join("file.txt"), outside.join("file.txt"));
        std::fs::write(&file, "project\n").unwrap();
        std::fs::write(&target, "outside\n").unwrap();
        let link = |to: &Path, path: &Path| {
            std::fs::rename(path, &parked).unwrap();
            std::os::unix::fs::symlink(to, path).unwrap();
        };

        let files = Guarded::disk();
        let mut platform = (Platform::builder().files(Arc::new(files.clone())))
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .build();
        let open = |platform: &mut Platform| {
            assert!(open_working_file(platform.shell_mut(), &file).unwrap());
            platform.flush_requests().unwrap();
        };
        let shown = |platform: &Platform| {
            let document = platform.shell().active_document().unwrap();
            assert_eq!(document.resource, file.to_str().unwrap());
            (document.provider.session()).map(|session| session.text().to_string())
        };
        let message = |platform: &Platform| {
            let document = platform.shell().active_document().unwrap().id;
            match platform.document_content(document) {
                Some(ViewContent::Source(source)) => source.message,
                _ => panic!("the file must be shown as a source"),
            }
        };
        let looked_at = file.clone();
        let paused = files.pause(move |_, path| path == looked_at);
        open(&mut platform);
        await_git(&mut platform, |_| paused.has_come());
        link(&target, &file);
        drop(paused);
        await_git(&mut platform, |platform| {
            message(platform).contains("it now resolves to")
        });
        assert_eq!(shown(&platform), None);
        std::fs::remove_file(&file).unwrap();
        std::fs::rename(&parked, &file).unwrap();
        platform
            .execute(&CommandId::literal(retrowork_editor::COMMAND_RELOAD), None)
            .unwrap();
        await_git(&mut platform, |platform| shown(platform).is_some());
        assert_eq!(shown(&platform).unwrap(), "project\n");

        // The open document keeps its text when its folder is replaced.
        open(&mut platform);
        link(&outside, &project);
        await_git(&mut platform, |platform| {
            (platform.shell().status()).contains("cannot read file on disk")
        });
        assert_eq!(shown(&platform).unwrap(), "project\n");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside\n");
    }

    #[test]
    fn a_change_opens_the_review_of_its_worktree_when_worktrees_overlap() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let nested = root.join("nested");
        let file = nested.join("file.txt");
        std::fs::create_dir(&nested).unwrap();
        init(&root);
        let removed = nested.join("parent-only.txt");
        std::fs::write(&removed, "parent only\n").unwrap();
        git(&root, &["add", "nested/parent-only.txt"]);
        git(&root, &["commit", "-m", "Track parent file"]);
        std::fs::write(&file, "outer staged\n").unwrap();
        git(&root, &["add", "nested/file.txt"]);
        init(&nested);
        git(&nested, &["add", "file.txt"]);
        git(&nested, &["commit", "-m", "Inner baseline"]);

        let mut platform = platform();
        let git_service = platform.services().get::<Git>().unwrap();
        let projects = [root.clone(), nested.clone()];
        std::fs::remove_file(&removed).unwrap();
        *git_service.repositories.borrow_mut() = Arc::new(Repositories::read(&projects));
        let leaf = |path: &str| TreeNode::leaf(navigation::file_id(Path::new(path)), "file.txt");
        let mut outer = vec![leaf("nested/file.txt")];
        let mut inner = vec![leaf("file.txt")];
        git_service.decorate(&root, &[PathBuf::from("nested")], &mut outer);
        git_service.decorate(&nested, &[], &mut inner);
        assert_eq!(outer[1].kind, Some(RowKind::GeneratedSource));
        assert_eq!(
            outer
                .iter()
                .map(TreeNode::display_label)
                .collect::<Vec<_>>(),
            ["file.txt [Added]", "nested/parent-only.txt [Deleted]"]
        );
        assert_eq!(
            inner
                .iter()
                .map(TreeNode::display_label)
                .collect::<Vec<_>>(),
            ["file.txt"]
        );

        let outer_row = changes::change_row_id(&root, Path::new("nested/file.txt"));
        let reviewed = |platform: &Platform| {
            let front = platform.shell().front_document().unwrap();
            assert_eq!(front.kind.as_str(), review::KIND);
            PathBuf::from(&front.resource)
        };
        send(&mut platform, ViewEvent::TreeActivate(outer_row.clone())).unwrap();
        assert_eq!(reviewed(&platform), root);

        std::fs::write(&file, "inner staged\n").unwrap();
        git(&nested, &["add", "file.txt"]);
        *git_service.repositories.borrow_mut() = Arc::new(Repositories::read(&projects));
        let inner_row = changes::change_row_id(&nested, Path::new("file.txt"));
        send(&mut platform, ViewEvent::TreePreview(inner_row)).unwrap();
        assert_eq!(reviewed(&platform), nested);
        send(&mut platform, ViewEvent::TreeActivate(outer_row)).unwrap();
        assert_eq!(reviewed(&platform), root);
    }
}
