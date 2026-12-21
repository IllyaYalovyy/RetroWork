//! Publishes Git snapshots through existing project, view and document contributions.

mod actions;
mod comparison;
mod sync;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Instant,
};

use retrowork_platform::{
    DocumentId, DocumentObserver, GutterMark, Inbox, MAX_GUTTER_MARKS, Severity, StatusLabel,
};

use super::{
    repository::{self, Kind, Status},
    review::{Base, Target, Working},
};
use crate::*;
use comparison::{Direction, ReviewKey, ReviewState};

const VIEW: &str = "git.changes";
const COMMAND: &str = "git.show-changes";
const POLL: Duration = Duration::from_secs(2);
const DEBOUNCE: Duration = Duration::from_millis(120);
const MAX_VIEW_ROWS: usize = 500;
const DELETED: &str = "git-deleted:";
const INDEX: &str = "index";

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
    review: Option<(ReviewKey, Target)>,
}

#[derive(Default, PartialEq, Eq)]
struct Repositories {
    projects: BTreeMap<PathBuf, Result<Option<PathBuf>, String>>,
    worktrees: BTreeMap<PathBuf, Result<Status, String>>,
    operations: BTreeMap<PathBuf, Result<Option<sync::InProgress>, String>>,
}

impl Repositories {
    fn read(projects: &[PathBuf]) -> Self {
        let mut result = Self::default();
        for project in projects {
            let repository = repository::discover(project)
                .map_err(|error| format!("{error:?}"))
                .map(|repo| {
                    repo.map(|repo| {
                        let root = repo.workdir().expect("discovered worktree").to_owned();
                        result.worktrees.entry(root.clone()).or_insert_with(|| {
                            result
                                .operations
                                .insert(root.clone(), sync::in_progress(&root));
                            repository::status(&repo).map_err(|error| format!("{error:?}"))
                        });
                        root
                    })
                });
            if !matches!(repository, Ok(None)) {
                result.projects.insert(project.clone(), repository);
            }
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

    /// Resolves file rows against the worktree that supplied their status.
    fn change_target(&self, id: &str) -> Option<Target> {
        let (group, rest) = id.split_once(':')?;
        let (length, paths) = rest.split_once(':')?;
        let (root, relative) = paths.split_at_checked(length.parse().ok()?)?;
        let root = navigation::file_id_path(root)?;
        let relative = navigation::file_id_path(relative.strip_prefix(':')?)?;
        let status = self.worktrees.get(root.as_ref())?.as_ref().ok()?;
        let file = status.files.get(relative.as_ref())?;
        let kind = match group {
            "Staged" => file.staged,
            "Unstaged" => file.unstaged,
            _ => None,
        }?;
        (kind != Kind::Ignored).then(|| Target {
            root: root.into_owned(),
            path: relative.into_owned(),
            staged: group == "Staged",
            kind,
            renamed_from: (kind == Kind::Renamed)
                .then(|| file.renamed_from.clone())
                .flatten(),
        })
    }

    fn worktree_for_project(&self, project: &Path) -> Option<(&Path, &Status)> {
        let root = self.projects.get(project)?.as_ref().ok()?.as_ref()?;
        let status = self.worktrees.get(root)?.as_ref().ok()?;
        Some((root, status))
    }

    /// Lists rows in traversal order even when a refresh removes the current row.
    fn neighbors(&self, target: &Target, direction: Direction) -> Vec<String> {
        let current = (&target.root, !target.staged, target.path.as_path());
        let mut rows = Vec::new();
        for (root, status) in &self.worktrees {
            let Ok(status) = status else { continue };
            let root_key = navigation::file_id(root);
            for (group, staged) in [("Staged", true), ("Unstaged", false)] {
                for (path, _) in changed_files(status, staged).take(MAX_VIEW_ROWS) {
                    let key = (root, !staged, path);
                    match direction {
                        Direction::Next if key > current => {
                            rows.push(change_row_id(group, &root_key, path))
                        }
                        Direction::Previous if key < current => {
                            rows.push(change_row_id(group, &root_key, path))
                        }
                        _ => {}
                    }
                }
            }
        }
        if matches!(direction, Direction::Previous) {
            rows.reverse();
        }
        rows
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

/// Owns a single worker and a latest-request mailbox. The UI publishes only
/// results for the current project set and the current document revision.
pub(crate) struct Git {
    workspace: Rc<ProjectWorkspace>,
    inbox: Inbox,
    worker: RefCell<Option<SyncSender<()>>>,
    request: Arc<Mutex<Request>>,
    repositories: RefCell<Arc<Repositories>>,
    selection: RefCell<ChangesSelection>,
    source: RefCell<Option<Source>>,
    source_error: RefCell<Option<String>>,
    /// The file and base that each open document's marks were compared with.
    marked: RefCell<BTreeMap<DocumentId, (PathBuf, Option<&'static str>)>>,
    review: RefCell<ReviewState>,
    actions: actions::Actions,
    sync: sync::Sync,
}

impl Git {
    pub(crate) fn contribute(
        cx: &mut ActivationContext<'_>,
        workspace: Rc<ProjectWorkspace>,
    ) -> Result<Rc<Self>, ActivationError> {
        let git = Rc::new(Self {
            workspace,
            inbox: cx.inbox().clone(),
            worker: RefCell::default(),
            request: Arc::default(),
            repositories: RefCell::default(),
            selection: RefCell::default(),
            source: RefCell::default(),
            source_error: RefCell::default(),
            marked: RefCell::default(),
            review: RefCell::default(),
            actions: actions::Actions::new(cx.inbox().clone()),
            sync: sync::Sync::default(),
        });
        cx.provide(git.clone())?;
        cx.manage(git.clone());
        cx.observe_documents(git.clone());
        cx.view(
            ViewId::literal(VIEW),
            "Changes",
            ViewLocation::Left,
            12,
            git.clone(),
        )?;
        cx.command(CommandId::literal(COMMAND), "Git Changes", |cx| {
            cx.shell.show_view(ViewId::literal(VIEW));
            Ok(())
        })?;
        cx.menu_item(
            MenuId::literal(retrowork_platform::core::MENU_VIEW),
            "git-changes",
            "Git Changes",
            CommandId::literal(COMMAND),
            None,
            165,
        )?;
        cx.key_binding("ctrl-alt-g", CommandId::literal(COMMAND), None)?;
        git.contribute_review(cx)?;
        git.contribute_actions(cx)?;
        git.contribute_sync(cx)?;
        Ok(git)
    }

    /// The branch of the active project, with any operation in progress.
    /// Limits, omitted filters and gutter errors are warnings with their
    /// explanation in the detail.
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
                let operation = project
                    .as_ref()
                    .and_then(|project| repos.projects.get(&project.root)?.as_ref().ok()?.as_ref())
                    .and_then(|root| repos.operations.get(root))
                    .map_or("", |state| match state {
                        Ok(Some(state)) => state.description(),
                        Ok(None) => "",
                        Err(_) => " · Repository state unavailable",
                    });
                let mut label = StatusLabel::new(format!("Git: {}{operation}", status.branch));
                let warnings = [
                    status.limited.then(|| "Status limit reached".to_owned()),
                    filter_warning(status),
                    gutter,
                ];
                let warnings = warnings.into_iter().flatten().collect::<Vec<_>>();
                if !warnings.is_empty() {
                    label.mark(Severity::Warning);
                }
                label.detail = Some(
                    std::iter::once(format!("Branch {}{operation}", status.branch))
                        .chain(warnings)
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                label
            }
            Some(Err(error)) => {
                let mut label = StatusLabel::new("Git: unavailable");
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
                let kind = status
                    .files
                    .get(&path)
                    .and_then(|file| match (file.staged, file.unstaged) {
                        (_, Some(Kind::Conflicted)) => Some(Kind::Conflicted),
                        (Some(Kind::Added), Some(Kind::Modified)) => Some(Kind::Added),
                        (staged, unstaged) => unstaged.or(staged),
                    })
                    .or_else(|| {
                        path.ancestors().skip(1).find_map(|parent| {
                            let ignored = status.files.get(parent)?.unstaged == Some(Kind::Ignored);
                            ignored.then_some(Kind::Ignored)
                        })
                    });
                if let Some(kind) = kind {
                    node.status = Some(format!("[{}]", kind.label()));
                }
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
            deleted.then(|| TreeNode {
                status: Some("[Deleted]".into()),
                kind: Some(navigation::file_kind(generated, path)),
                id: format!("{DELETED}{}", navigation::file_id(path)),
                label: path.display().to_string(),
                is_folder: false,
                expanded: false,
                children: Vec::new(),
            })
        });
        nodes.extend(deleted.take(MAX_VIEW_ROWS));
    }

    fn publish_gutter(&self, source: &Source, result: GutterResult, cx: &mut CommandContext<'_>) {
        if cx.shell.comparison(source.document).is_some() {
            return;
        }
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
        Self::show_marks(
            source.document,
            source.revision,
            result.unwrap_or_default(),
            INDEX,
            cx,
        );
    }

    /// Clears the active document's marks when they describe another file or
    /// base. Marks of the same comparison stay: the platform moves them with
    /// each edit until the refreshed comparison replaces them.
    fn drop_unrelated_marks(&self, request: &Request, cx: &mut CommandContext<'_>) {
        let mut marked = self.marked.borrow_mut();
        marked.retain(|document, _| cx.shell.document(*document).is_some());
        let Some((source, _)) = &request.source else {
            return;
        };
        let base = request
            .review
            .as_ref()
            .map_or(Some(INDEX), |(key, target)| key.mark_base(target));
        let subject = (source.path.clone(), base);
        if marked
            .insert(source.document, subject.clone())
            .is_some_and(|previous| previous != subject)
        {
            let _ = cx.clear_gutter_marks(source.document);
        }
    }

    fn show_marks(
        document: DocumentId,
        revision: u64,
        marks: impl IntoIterator<Item = (usize, Kind)>,
        base: &str,
        cx: &mut CommandContext<'_>,
    ) {
        let _ = cx.clear_gutter_marks(document);
        for (line, kind) in marks {
            let tone = match kind {
                Kind::Added => Tone::Info,
                Kind::Modified => Tone::Warning,
                Kind::Deleted => Tone::Error,
                _ => continue,
            };
            let mark = GutterMark {
                line,
                kind: kind.label().to_ascii_lowercase(),
                description: format!("Git: {} relative to {base}", kind.label()),
            };
            if cx
                .set_gutter_mark_with_tone(document, revision, mark, tone)
                .is_err()
            {
                break;
            }
        }
    }

    fn wake(&self, cx: &mut CommandContext<'_>) {
        let mut worker = self.worker.borrow_mut();
        if worker.is_none() {
            let (send, receive) = mpsc::sync_channel(1);
            let request = self.request.clone();
            let inbox = self.inbox.clone();
            match thread::Builder::new()
                .name("retrowork-git".into())
                .spawn(move || run(request, receive, &inbox))
            {
                Ok(_) => *worker = Some(send),
                Err(error) => {
                    cx.shell
                        .set_status(format!("Git worker could not start: {error}"));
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
        let projects: Vec<_> = self
            .workspace
            .open_projects()
            .into_iter()
            .map(|project| project.root)
            .collect();
        let mut request = self.request.lock().expect("Git request");
        let review_changed = self.update_review(&mut request, cx.shell);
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
        if request.projects == projects && !source_changed && !review_changed {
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
fn run(request: Arc<Mutex<Request>>, wake: Receiver<()>, inbox: &Inbox) {
    let mut last = Request::default();
    let mut repositories = Arc::new(Repositories::default());
    let mut published = false;
    let mut last_gutter: Option<(Source, GutterResult)> = None;
    let mut next_poll = Instant::now();
    let mut base = None;
    loop {
        let wait = if last.projects.is_empty() && last.source.is_none() {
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
        let current = request.lock().expect("Git request").clone();
        let poll = Instant::now() >= next_poll || current.saved != last.saved;
        if current.review != last.review
            && let Some((key, target)) = &current.review
        {
            let (serial, cached) = base.get_or_insert_with(|| (key.serial, Base::load(target)));
            if *serial != key.serial {
                *cached = Base::load(target);
                *serial = key.serial;
            }
            let working = if key.missing {
                Working::Missing
            } else if let Some((source, text)) = &current.source
                && source.document == key.document
                && Some(source.revision) == key.revision
            {
                Working::Text(text)
            } else if let Some(text) = &key.read_only {
                Working::ReadOnly(text)
            } else {
                Working::Unavailable(
                    key.unavailable
                        .as_deref()
                        .unwrap_or("Waiting for working text"),
                )
            };
            let result = cached.compare(target, working);
            let patch = key
                .staged_patch
                .then(|| crate::git::mutation::diff(target, true));
            let key = key.clone();
            if inbox
                .post_blocking(Box::new(move |cx| {
                    if let Some(git) = cx.services.get::<Git>() {
                        git.publish_review(key, result, patch, cx);
                    }
                }))
                .is_err()
            {
                return;
            }
        }
        let left_review = last.review.is_some() && current.review.is_none();
        if current.review.is_none()
            && (poll
                || left_review
                || current.source.as_ref().map(|(source, _)| source)
                    != last.source.as_ref().map(|(source, _)| source))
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
            if last_gutter != gutter || left_review {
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
            let fresh = Arc::new(Repositories::read(&current.projects));
            next_poll = Instant::now() + POLL;
            if repositories != fresh || (published && current.projects != last.projects) {
                published = true;
                repositories = fresh.clone();
                let projects = current.projects.clone();
                if inbox
                    .post_blocking(Box::new(move |cx| {
                        if let Some(git) = cx.services.get::<Git>()
                            && git.request.lock().expect("Git request").projects == projects
                        {
                            git.retain_commit_drafts(&fresh);
                            *git.repositories.borrow_mut() = fresh;
                        }
                    }))
                    .is_err()
                {
                    return;
                }
            }
        }
        last = current;
    }
}

impl ViewProvider for Git {
    fn content(&self, shell: &Shell) -> ViewContent {
        let repos = self.repositories.borrow();
        let selection = self.selection.borrow();
        let projects = self.workspace.open_projects();
        let folder = |kind, id: String, label: String, children| TreeNode {
            status: None,
            kind: Some(kind),
            expanded: !selection.collapsed.contains(&id),
            id,
            label,
            is_folder: true,
            children,
        };
        let mut roots = Vec::new();
        for (root, status) in &repos.worktrees {
            let key = navigation::file_id(root);
            let (label, children) = match status {
                Ok(status) => {
                    let generated: Vec<_> = projects
                        .iter()
                        .filter_map(|project| {
                            let (worktree, _) = repos.worktree_for_project(&project.root)?;
                            let prefix = project.root.strip_prefix(root).ok()?;
                            (worktree == root).then_some((project, prefix))
                        })
                        .flat_map(|(project, prefix)| {
                            project.generated.iter().map(|path| prefix.join(path))
                        })
                        .collect();
                    let group = |title: &str, staged: bool| {
                        let mut children = changed_files(status, staged)
                            .map(|(relative, kind)| TreeNode {
                                status: Some(format!("[{}]", kind.label())),
                                kind: Some(navigation::file_kind(&generated, relative)),
                                id: change_row_id(title, &key, relative),
                                label: status.files[relative]
                                    .renamed_from
                                    .as_ref()
                                    .filter(|_| kind == Kind::Renamed)
                                    .map_or_else(
                                        || relative.display().to_string(),
                                        |old| format!("{} → {}", old.display(), relative.display()),
                                    ),
                                is_folder: false,
                                expanded: false,
                                children: Vec::new(),
                            })
                            .take(MAX_VIEW_ROWS + 1)
                            .collect::<Vec<_>>();
                        let label = if children.len() > MAX_VIEW_ROWS {
                            children.pop();
                            format!("{title} (first {MAX_VIEW_ROWS} files)")
                        } else {
                            title.into()
                        };
                        folder(RowKind::Folder, format!("{title}:{key}"), label, children)
                    };
                    let suffix = if status.limited {
                        " (status limit reached)"
                    } else {
                        ""
                    };
                    (
                        format!(
                            "{}{suffix}{}",
                            root.display(),
                            filter_warning(status)
                                .map(|warning| format!(" · {warning}"))
                                .unwrap_or_default()
                        ),
                        vec![group("Staged", true), group("Unstaged", false)],
                    )
                }
                Err(error) => (format!("{} · Git: {error}", root.display()), Vec::new()),
            };
            roots.push(folder(
                RowKind::Repository,
                format!("repo:{key}"),
                label,
                children,
            ));
        }
        for (project, result) in &repos.projects {
            if let Err(error) = result {
                roots.push(folder(
                    RowKind::Repository,
                    format!("error:{}", navigation::file_id(project)),
                    format!("{} · Git: {error}", project.display()),
                    Vec::new(),
                ));
            }
        }
        let (selected, follows) = (selection.follow).shown(VIEW, selection.selected.as_deref());
        ViewContent::Tree(TreeModel {
            roots,
            selected,
            follows,
            input: self.commit_input(shell),
            empty_hint: "Open a project inside a Git worktree.".into(),
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::TreeActivate(id) = event {
            if self.repositories.borrow().change_target(&id).is_some() {
                self.open_review(id, None, cx)?;
            }
            return Ok(());
        }
        match event {
            ViewEvent::InputEdited(text) => {
                self.edit_commit_message(text);
                return Ok(());
            }
            ViewEvent::InputSubmitted(text) => return self.commit(false, &text, cx),
            ViewEvent::InputAction { action, text } if action == "commit" || action == "amend" => {
                return self.commit(action == "amend", &text, cx);
            }
            _ => {}
        }
        let mut selection = self.selection.borrow_mut();
        match event {
            ViewEvent::TreeToggle(id) => {
                if !selection.collapsed.remove(&id) {
                    selection.collapsed.insert(id.clone());
                }
                selection.selected = Some(id);
            }
            ViewEvent::TreeSelect(id) => selection.selected = Some(id),
            _ => return Ok(()),
        }
        selection.follow.pick();
        Ok(())
    }
}

impl Git {
    /// Highlights the change of the active document and opens the rows above it.
    fn follow_document(&self, shell: &Shell) {
        let mut selection = self.selection.borrow_mut();
        if selection.follow.update(shell, &[VIEW]).is_none() {
            return;
        }
        let change = self.active_change(shell, &selection);
        let row = change.map(|(group, key, path)| {
            selection.collapsed.remove(&format!("repo:{key}"));
            selection.collapsed.remove(&format!("{group}:{key}"));
            change_row_id(group, &key, &path)
        });
        selection.follow.row = row;
    }

    /// The group, worktree key and path of the active document's change. The
    /// compared side comes first, then the side the user chose.
    fn active_change(
        &self,
        shell: &Shell,
        selection: &ChangesSelection,
    ) -> Option<(&'static str, String, PathBuf)> {
        let repos = self.repositories.borrow();
        let file = |target: &Target| target.root.join(&target.path);
        let compared = self.comparison_target(shell);
        let path = match &compared {
            Some(target) => file(target),
            None => selection.follow.path()?.to_owned(),
        };
        let staged = compared
            .or_else(|| repos.change_target(selection.selected.as_deref()?))
            .is_some_and(|target| target.staged && file(&target) == path);
        let (root, status) = repos
            .worktrees
            .iter()
            .filter(|(root, _)| path.starts_with(root))
            .max_by_key(|(root, _)| root.components().count())?;
        let status = status.as_ref().ok()?;
        let relative = path.strip_prefix(root).ok()?;
        let side = [staged, !staged].into_iter().find(|&side| {
            changed_files(status, side)
                .take(MAX_VIEW_ROWS)
                .any(|(changed, _)| changed == relative)
        })?;
        let group = if side { "Staged" } else { "Unstaged" };
        Some((group, navigation::file_id(root), relative.to_owned()))
    }
}

fn changed_files(status: &Status, staged: bool) -> impl Iterator<Item = (&Path, Kind)> {
    status.files.iter().filter_map(move |(path, file)| {
        let kind = if staged { file.staged } else { file.unstaged }?;
        (kind != Kind::Ignored).then_some((path.as_path(), kind))
    })
}

fn change_row_id(group: &str, worktree_key: &str, relative: &Path) -> String {
    format!(
        "{group}:{}:{worktree_key}:{}",
        worktree_key.len(),
        navigation::file_id(relative)
    )
}

fn filter_warning(status: &Status) -> Option<String> {
    (status.skipped_filters != 0).then(|| {
        format!(
            "Content status omitted for {} paths requiring external Git filters",
            status.skipped_filters
        )
    })
}

/// Queues a checked open without following links. Returns false when the file is missing.
fn open_working_file(shell: &mut Shell, path: &Path) -> Result<bool, CommandError> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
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
    shell.open_document_at_checked_path(
        retrowork_platform::DocumentKind::literal(retrowork_editor::DOCUMENT_SOURCE),
        resolved,
        ViewEvent::Jump(None),
    )?;
    Ok(true)
}

/// Finds the project of a deleted row so its context actions use that project.
pub(crate) fn deleted_project(id: &str) -> Option<&str> {
    let (project, row) = id.split_once('/')?;
    row.starts_with(DELETED).then_some(project)
}

#[cfg(test)]
mod tests {
    use retrowork_platform::{Platform, ViewTarget};

    use super::comparison::{CLOSE, REVERT};
    use super::*;
    use crate::git::repository::tests::{git, init};

    fn platform() -> Platform {
        Platform::builder()
            .module(retrowork_editor::EditorModule)
            .module(ProjectsModule::default())
            .build()
    }

    fn staged_row(platform: &Platform, root: &Path, file: &Path) -> String {
        let ViewContent::Tree(tree) = platform.view_content(&ViewId::literal(VIEW)).unwrap() else {
            panic!("Changes must be a tree");
        };
        let root = tree
            .roots
            .iter()
            .find(|row| row.label == root.to_str().unwrap())
            .unwrap();
        let staged = root
            .children
            .iter()
            .find(|row| row.label == "Staged")
            .unwrap();
        staged
            .children
            .iter()
            .find(|row| row.label == file.to_string_lossy())
            .unwrap()
            .id
            .clone()
    }

    fn activate(platform: &mut Platform, row: String) -> Result<(), CommandError> {
        platform.view_event(
            &ViewTarget::View(ViewId::literal(VIEW)),
            ViewEvent::TreeActivate(row),
        )
    }

    fn await_review(platform: &mut Platform, message: &str) -> DocumentId {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            platform.pump();
            if let Some(document) = platform.shell().active_document()
                && platform
                    .shell()
                    .comparison(document.id)
                    .is_some_and(|model| model.message.contains(message))
            {
                return document.id;
            }
            assert!(
                Instant::now() < deadline,
                "comparison never reached {message:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn await_git(platform: &mut Platform, mut ready: impl FnMut(&Platform) -> bool) {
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

    fn open_session(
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

    fn select_file(platform: &mut Platform, root: &Path, group: &str, path: &Path) {
        let service = platform.services().get::<Git>().unwrap();
        *service.repositories.borrow_mut() = Arc::new(Repositories::read(&[root.to_owned()]));
        platform
            .view_event(
                &ViewTarget::View(ViewId::literal(VIEW)),
                ViewEvent::TreeSelect(change_row_id(group, &navigation::file_id(root), path)),
            )
            .unwrap();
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

        let change = |platform: &Platform, view, label: &str, status: &str| {
            let ViewContent::Tree(tree) = platform.view_content(&ViewId::literal(view)).unwrap()
            else {
                panic!("expected a tree")
            };
            assert!(tree.visible().iter().any(|(_, row)| {
                row.label == label
                    && row.status.as_deref() == Some(status)
                    && row.kind == Some(RowKind::GeneratedSource)
            }));
        };

        fs::write(&path, "changed\n").unwrap();
        *service.repositories.borrow_mut() =
            Arc::new(Repositories::read(std::slice::from_ref(&project)));
        change(&platform, VIEW, "nested/generated/model.rs", "[Modified]");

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
        let row = |group, root: &Path, name: &str| {
            change_row_id(group, &navigation::file_id(root), Path::new(name))
        };
        let mut platform = platform();
        let service = platform.services().get::<Git>().unwrap();
        *service.repositories.borrow_mut() = Arc::new(Repositories::read(&roots));
        platform.shell_mut().show_view(ViewId::literal(VIEW));
        platform.flush_requests().unwrap();
        // The row shown as selected. It is visible, and the worktree to commit
        // stays the one the user chose below.
        let highlighted = |platform: &Platform| {
            let Some(ViewContent::Tree(tree)) = platform.view_content(&ViewId::literal(VIEW))
            else {
                panic!("Changes must be a tree");
            };
            let caption = tree.input.as_ref().unwrap().caption.as_deref();
            assert!(caption.unwrap().starts_with("Commit to first"));
            let selected = tree.selected.clone()?;
            assert!(tree.visible().iter().any(|(_, row)| row.id == selected));
            Some(selected)
        };

        let group = format!("Unstaged:{}", navigation::file_id(first));
        platform
            .view_event(
                &ViewTarget::View(ViewId::literal(VIEW)),
                ViewEvent::TreeToggle(group.clone()),
            )
            .unwrap();
        assert_eq!(highlighted(&platform), Some(group));
        for (root, name, change) in [
            (first, "same.txt", Some("Unstaged")),
            (second, "same.txt", Some("Unstaged")),
            (second, "clean.txt", None),
            (first, "both.txt", Some("Unstaged")),
        ] {
            open_session(&mut platform, &root.join(name));
            assert_eq!(
                highlighted(&platform),
                change.map(|group| row(group, root, name))
            );
        }

        // The compared side stays highlighted, also after another tab.
        activate(&mut platform, row("Staged", first, "both.txt")).unwrap();
        let compared = await_review(&mut platform, "hunk");
        let staged = Some(row("Staged", first, "both.txt"));
        assert_eq!(highlighted(&platform), staged);
        open_session(&mut platform, &second.join("same.txt"));
        platform
            .view_event(
                &ViewTarget::View(ViewId::literal(VIEW)),
                ViewEvent::TreeSelect(row("Unstaged", first, "both.txt")),
            )
            .unwrap();
        platform.activate_document(compared);
        assert_eq!(highlighted(&platform), staged);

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
        fs::write(&path, "changed\n").unwrap();
        let mut platform = platform();
        let (document, session) = open_session(&mut platform, &path);

        let ask = |platform: &mut Platform| {
            select_file(platform, &root, "Unstaged", relative);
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
                .any(|line| line.text.contains("no longer matches"))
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
        select_file(&mut platform, &root, "Unstaged", Path::new("module"));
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
        select_file(&mut platform, &root, "Unstaged", relative);
        let view = ViewId::literal(VIEW);
        let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
            panic!("expected Changes tree")
        };
        assert!(
            tree.input
                .unwrap()
                .caption
                .unwrap()
                .contains("Unsaved text excluded")
        );

        platform
            .execute(&CommandId::literal("git.stage-file"), None)
            .unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Staged file.")
        });
        assert!(platform.shell().status().contains("alias.txt"));
        select_file(&mut platform, &root, "Staged", relative);
        platform.view_content(&view).unwrap();
        platform
            .view_event(
                &ViewTarget::View(view),
                ViewEvent::InputSubmitted("Saved snapshot".into()),
            )
            .unwrap();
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
        select_file(&mut platform, &root, "Staged", relative);
        let view = ViewId::literal(VIEW);
        let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
            panic!("expected Changes tree");
        };
        assert!(
            tree.input
                .unwrap()
                .caption
                .unwrap()
                .contains("Unsaved text excluded")
        );
        platform
            .view_event(
                &ViewTarget::View(view),
                ViewEvent::InputAction {
                    action: "amend".into(),
                    text: "Amended message".into(),
                },
            )
            .unwrap();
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
        select_file(&mut platform, &root, "Unstaged", relative);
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
        select_file(&mut platform, &root, "Staged", relative);
        let view = ViewId::literal(VIEW);
        let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
            panic!("expected Changes tree");
        };
        assert!(
            tree.input
                .unwrap()
                .caption
                .unwrap()
                .contains("Unsaved text excluded")
        );
        platform
            .view_event(
                &ViewTarget::View(view),
                ViewEvent::InputAction {
                    action: "amend".into(),
                    text: "Amended message".into(),
                },
            )
            .unwrap();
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
        select_file(&mut platform, &root, "Unstaged", relative);
        platform
            .execute(&CommandId::literal("git.stage-file"), None)
            .unwrap();
        await_git(&mut platform, |platform| {
            platform.shell().status().starts_with("Staged file")
        });
        assert_eq!(command(&["show", ":note.txt"], None), b"selected\n");
        assert_eq!(command(&["show", ":note.txt"], Some(&alternate)), b"base\n");

        fs::write(&path, "unstaged\n").unwrap();
        select_file(&mut platform, &root, "Unstaged", relative);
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
        assert_eq!(fs::read(&path).unwrap(), b"selected\n");

        select_file(&mut platform, &root, "Staged", relative);
        let view = ViewId::literal(VIEW);
        platform.view_content(&view).unwrap();
        platform
            .view_event(
                &ViewTarget::View(view),
                ViewEvent::InputSubmitted("Selected only".into()),
            )
            .unwrap();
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
        select_file(&mut platform, &root, "Unstaged", Path::new("note.txt"));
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
        let view = ViewId::literal(VIEW);
        let row = staged_row(&platform, &root, Path::new("source.txt"));
        platform
            .view_event(&ViewTarget::View(view.clone()), ViewEvent::TreeSelect(row))
            .unwrap();
        platform.view_content(&view).unwrap();
        let submit = |platform: &mut Platform| {
            platform
                .view_event(
                    &ViewTarget::View(view.clone()),
                    ViewEvent::InputAction {
                        action: "commit".into(),
                        text: "Keep staged snapshot".into(),
                    },
                )
                .unwrap();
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
        let Some(ViewContent::Tree(tree)) = platform.view_content(&view) else {
            panic!("expected Changes tree")
        };
        assert_eq!(tree.input.unwrap().initial_text, "Keep staged snapshot");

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
    fn reviews_a_staged_modification_after_the_working_file_disappears() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("source.txt");
        init(&root);
        std::fs::write(&path, "head\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        std::fs::write(&path, "index\n").unwrap();
        git(&root, &["add", "source.txt"]);
        std::fs::remove_file(&path).unwrap();

        let mut platform = platform();
        let git = platform.services().get::<Git>().unwrap();
        *git.repositories.borrow_mut() = Arc::new(Repositories::read(std::slice::from_ref(&root)));
        let row = staged_row(&platform, &root, Path::new("source.txt"));
        activate(&mut platform, row.clone()).unwrap();
        let missing = await_review(&mut platform, "1 hunk");
        let model = platform.shell().comparison(missing).unwrap();
        assert!(model.title.starts_with("HEAD"));
        assert!(model.message.starts_with("Modified"));
        assert!(
            platform
                .shell()
                .active_document()
                .unwrap()
                .provider
                .session()
                .is_none()
        );

        std::fs::write(&path, "working\n").unwrap();
        activate(&mut platform, row.clone()).unwrap();
        let working = await_review(&mut platform, "1 hunk");
        let session = platform
            .shell()
            .active_document()
            .unwrap()
            .provider
            .session()
            .unwrap();
        let draft = ropey::Rope::from("draft\n");
        platform
            .source_edits(
                working,
                &[retrowork_platform::document_session::SourceEdit {
                    old_range: 0.."working\n".len(),
                    new_end: draft.len(),
                    text: draft,
                }],
            )
            .unwrap();
        std::fs::remove_file(path).unwrap();
        activate(&mut platform, row).unwrap();
        assert_eq!(await_review(&mut platform, "1 hunk"), working);
        assert_eq!(session.text(), "draft\n");
    }

    #[test]
    fn review_reuses_the_open_source_and_recomputes_after_a_revert_and_retry() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("source.txt");
        init(&root);
        std::fs::write(&path, "head\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "Base"]);
        std::fs::write(&path, "index\n").unwrap();
        git(&root, &["add", "source.txt"]);
        std::fs::write(&path, "working\n").unwrap();
        let mut platform = platform();
        let git_service = platform.services().get::<Git>().unwrap();
        *git_service.repositories.borrow_mut() =
            Arc::new(Repositories::read(std::slice::from_ref(&root)));
        retrowork_editor::open_source_file(platform.shell_mut(), &path);
        platform.flush_requests().unwrap();
        let original = platform.shell().active_document().unwrap().id;

        let staged = staged_row(&platform, &root, Path::new("source.txt"));
        activate(&mut platform, staged).unwrap();
        assert_eq!(await_review(&mut platform, "1 hunk"), original);
        let session = platform
            .shell()
            .active_document()
            .unwrap()
            .provider
            .session()
            .unwrap();
        let before_edit = session.revision();
        let old_key = git_service
            .request
            .lock()
            .unwrap()
            .review
            .as_ref()
            .unwrap()
            .0
            .clone();
        let draft = ropey::Rope::from("unsaved\n");
        platform
            .source_edits(
                original,
                &[retrowork_platform::document_session::SourceEdit {
                    old_range: 0.."working\n".len(),
                    new_end: draft.len(),
                    text: draft,
                }],
            )
            .unwrap();
        assert_ne!(session.revision(), before_edit);
        assert!(platform.execute(&CommandId::literal(REVERT), None).is_err());
        assert_eq!(session.text(), "unsaved\n");

        let request = git_service.request.lock().unwrap().review.clone().unwrap();
        assert_ne!(old_key.revision, request.0.revision);
        assert!(!git_service.is_current(&old_key));
        await_review(&mut platform, "1 hunk");
        platform.execute(&CommandId::literal(REVERT), None).unwrap();
        assert_eq!(session.text(), "head\n");
        assert_eq!(session.replacements(), 1);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "working\n");
        await_review(&mut platform, "No text changes");
        platform.execute(&CommandId::literal(CLOSE), None).unwrap();
        assert_eq!(platform.shell().active_document().unwrap().id, original);
        assert!(platform.shell().comparison(original).is_none());
    }

    #[test]
    fn changes_activation_refuses_a_staged_link_to_an_external_file() {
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
        let row = staged_row(&platform, &root, Path::new("link.txt"));
        let error = activate(&mut platform, row.clone()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Symbolic links cannot be opened")
        );
        assert!(platform.shell().documents().is_empty());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside\n");

        // A replacement is checked again when the user retries the same row.
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "local\n").unwrap();
        activate(&mut platform, row).unwrap();
        let document = platform.shell().active_document().unwrap();
        assert_eq!(document.resource, link.to_str().unwrap());
    }

    #[test]
    fn queued_changes_open_rejects_a_replaced_file_or_parent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = root.join("project");
        let outside = root.join("outside");
        let parked = root.join("parked");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let file = project.join("file.txt");
        let target = outside.join("file.txt");
        std::fs::write(&file, "project\n").unwrap();
        std::fs::write(&target, "outside\n").unwrap();

        let mut platform = platform();
        let dispatch = |platform: &mut Platform| platform.flush_requests();
        open_working_file(platform.shell_mut(), &file).unwrap();
        std::fs::rename(&file, &parked).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert!(
            dispatch(&mut platform)
                .unwrap_err()
                .to_string()
                .contains("working path changed")
        );
        assert!(platform.shell().documents().is_empty());
        std::fs::remove_file(&file).unwrap();
        std::fs::rename(&parked, &file).unwrap();

        open_working_file(platform.shell_mut(), &file).unwrap();
        dispatch(&mut platform).unwrap();
        assert_eq!(
            platform.shell().active_document().unwrap().resource,
            file.to_str().unwrap()
        );
        retrowork_editor::open_source_file(platform.shell_mut(), &target);
        dispatch(&mut platform).unwrap();
        open_working_file(platform.shell_mut(), &file).unwrap();
        dispatch(&mut platform).unwrap();

        open_working_file(platform.shell_mut(), &file).unwrap();
        std::fs::rename(&project, &parked).unwrap();
        std::os::unix::fs::symlink(&outside, &project).unwrap();
        assert!(
            dispatch(&mut platform)
                .unwrap_err()
                .to_string()
                .contains("working path changed")
        );
        assert_eq!(
            platform.shell().active_document().unwrap().resource,
            file.to_str().unwrap()
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside\n");
    }

    #[test]
    fn changes_activation_uses_the_staging_worktree_for_overlapping_files() {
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
        let leaf = |path: &str| TreeNode {
            status: None,
            kind: None,
            id: navigation::file_id(Path::new(path)),
            label: "file.txt".into(),
            is_folder: false,
            expanded: false,
            children: Vec::new(),
        };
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

        let outer_row = staged_row(&platform, &root, Path::new("nested/file.txt"));
        activate(&mut platform, outer_row.clone()).unwrap();
        assert_eq!(
            platform.shell().active_document().unwrap().resource,
            file.to_str().unwrap()
        );

        std::fs::write(&file, "inner staged\n").unwrap();
        git(&nested, &["add", "file.txt"]);
        *git_service.repositories.borrow_mut() = Arc::new(Repositories::read(&projects));
        let inner_row = staged_row(&platform, &nested, Path::new("file.txt"));
        assert_ne!(outer_row, inner_row);
        activate(&mut platform, inner_row).unwrap();
        activate(&mut platform, outer_row).unwrap();
        assert_eq!(
            platform.shell().active_document().unwrap().resource,
            file.to_str().unwrap()
        );
    }
}
