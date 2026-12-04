//! Publishes Git snapshots through existing project, view and document contributions.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Instant,
};

use retrowork_platform::{DocumentId, DocumentObserver, GutterMark, Inbox, MAX_GUTTER_MARKS};

use super::repository::{self, Kind, Status};
use crate::*;

const VIEW: &str = "git.changes";
const COMMAND: &str = "git.show-changes";
const POLL: Duration = Duration::from_secs(2);
const DEBOUNCE: Duration = Duration::from_millis(120);
const MAX_VIEW_ROWS: usize = 500;
const DELETED: &str = "git-deleted:";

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
}

#[derive(Default, PartialEq, Eq)]
struct Repositories {
    projects: BTreeMap<PathBuf, Result<Option<PathBuf>, String>>,
    worktrees: BTreeMap<PathBuf, Result<Status, String>>,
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
    fn change_target(&self, id: &str) -> Option<(PathBuf, Kind)> {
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
        (kind != Kind::Ignored).then(|| (root.join(relative), kind))
    }

    fn worktree_for_project(&self, project: &Path) -> Option<(&Path, &Status)> {
        let root = self.projects.get(project)?.as_ref().ok()?.as_ref()?;
        let status = self.worktrees.get(root)?.as_ref().ok()?;
        Some((root, status))
    }
}

#[derive(Default)]
struct ChangesSelection {
    selected: Option<String>,
    collapsed: BTreeSet<String>,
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
        });
        cx.provide(git.clone())?;
        cx.observe_documents(git.clone());
        let status = git.clone();
        cx.status_item(move |_| status.status_text());
        cx.view(
            ViewId::literal(VIEW),
            "Changes",
            ViewLocation::Bottom,
            55,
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
        Ok(git)
    }

    fn status_text(&self) -> Option<String> {
        let repos = self.repositories.borrow();
        let project = self.workspace.project();
        let status = project
            .as_ref()
            .and_then(|project| repos.status_for_project(&project.root));
        let gutter = self.source_error.borrow();
        match status {
            Some(Ok(status)) => {
                let suffix = if status.limited {
                    " (status limit reached)"
                } else {
                    ""
                };
                let detail = gutter
                    .as_ref()
                    .map_or_else(String::new, |error| format!(" · Gutter: {error}"));
                let filters = filter_warning(status);
                Some(format!("Git: {}{suffix}{filters}{detail}", status.branch))
            }
            Some(Err(error)) => Some(format!("Git: {error}")),
            None => gutter.as_ref().map(|error| format!("Git gutter: {error}")),
        }
    }

    /// Labels visible paths and lists tracked deletions after their disk rows disappear.
    pub(crate) fn decorate(&self, project: &Path, nodes: &mut Vec<TreeNode>) {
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
                    node.label.push_str(&format!(" [{}]", kind.label()));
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
                id: format!("{DELETED}{}", navigation::file_id(path)),
                label: format!("{} [Deleted]", path.display()),
                is_folder: false,
                expanded: false,
                children: Vec::new(),
            })
        });
        nodes.extend(deleted.take(MAX_VIEW_ROWS));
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
        let _ = cx.clear_gutter_marks(source.document);
        *self.source_error.borrow_mut() = result.as_ref().err().cloned();
        for (line, kind) in result.unwrap_or_default() {
            let tone = match kind {
                Kind::Added => Tone::Info,
                Kind::Modified => Tone::Warning,
                Kind::Deleted => Tone::Error,
                _ => continue,
            };
            let mark = GutterMark {
                line,
                kind: kind.label().to_ascii_lowercase(),
                description: format!("Git: {} relative to index", kind.label()),
            };
            if cx
                .set_gutter_mark_with_tone(source.document, source.revision, mark, tone)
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
        let active = cx.shell.active_document().and_then(|document| {
            Some((
                document.id,
                document.backing_file()?,
                document.provider.session()?,
            ))
        });
        let mut request = self.request.lock().expect("Git request");
        let mut current = self.source.borrow_mut();
        let source_changed = match (&*current, &active) {
            (Some(old), Some((id, path, session))) => {
                old.document != *id || old.path != *path || old.revision != session.revision()
            }
            (None, None) => false,
            _ => true,
        };
        if request.projects == projects && !source_changed {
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
            if let Some(previous) = current.as_ref() {
                let _ = cx.clear_gutter_marks(previous.document);
            }
            *current = request.source.as_ref().map(|(source, _)| source.clone());
        }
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
                let publish = gutter.as_ref().is_some_and(|(source, result)| {
                    !matches!(result, Ok(marks) if marks.is_empty())
                        || last_gutter.as_ref().is_some_and(|(old, result)| {
                            old.document == source.document
                                && old.path == source.path
                                && !matches!(result, Ok(marks) if marks.is_empty())
                        })
                });
                last_gutter.clone_from(&gutter);
                if publish
                    && let Some((source, result)) = gutter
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
    fn content(&self, _: &Shell) -> ViewContent {
        let repos = self.repositories.borrow();
        let selection = self.selection.borrow();
        let folder = |id: String, label: String, children| TreeNode {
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
                    let group = |title: &str, staged: bool| {
                        let mut children = status
                            .files
                            .iter()
                            .filter_map(|(relative, file)| {
                                let kind = if staged { file.staged } else { file.unstaged }?;
                                (kind != Kind::Ignored).then(|| TreeNode {
                                    id: change_row_id(title, &key, relative),
                                    label: format!("{} [{}]", relative.display(), kind.label()),
                                    is_folder: false,
                                    expanded: false,
                                    children: Vec::new(),
                                })
                            })
                            .take(MAX_VIEW_ROWS + 1)
                            .collect::<Vec<_>>();
                        let label = if children.len() > MAX_VIEW_ROWS {
                            children.pop();
                            format!("{title} (first {MAX_VIEW_ROWS} files)")
                        } else {
                            title.into()
                        };
                        folder(format!("{title}:{key}"), label, children)
                    };
                    let suffix = if status.limited {
                        " (status limit reached)"
                    } else {
                        ""
                    };
                    (
                        format!("{}{suffix}{}", root.display(), filter_warning(status)),
                        vec![group("Staged", true), group("Unstaged", false)],
                    )
                }
                Err(error) => (format!("{} · Git: {error}", root.display()), Vec::new()),
            };
            roots.push(folder(format!("repo:{key}"), label, children));
        }
        for (project, result) in &repos.projects {
            if let Err(error) = result {
                roots.push(folder(
                    format!("error:{}", navigation::file_id(project)),
                    format!("{} · Git: {error}", project.display()),
                    Vec::new(),
                ));
            }
        }
        ViewContent::Tree(TreeModel {
            roots,
            selected: selection.selected.clone(),
            input: None,
            empty_hint: "Open a project inside a Git worktree.".into(),
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut selection = self.selection.borrow_mut();
        match event {
            ViewEvent::TreeToggle(id) => {
                if !selection.collapsed.remove(&id) {
                    selection.collapsed.insert(id.clone());
                }
                selection.selected = Some(id);
            }
            ViewEvent::TreeSelect(id) => selection.selected = Some(id),
            ViewEvent::TreeActivate(id) => {
                if let Some((path, kind)) = self.repositories.borrow().change_target(&id) {
                    open_working_file(cx.shell, &path, kind)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn change_row_id(group: &str, worktree_key: &str, relative: &Path) -> String {
    format!(
        "{group}:{}:{worktree_key}:{}",
        worktree_key.len(),
        navigation::file_id(relative)
    )
}

fn filter_warning(status: &Status) -> String {
    if status.skipped_filters == 0 {
        String::new()
    } else {
        format!(
            " · Content status omitted for {} paths requiring external Git filters",
            status.skipped_filters
        )
    }
}

/// Opens an ordinary working file without following a link from a Git change.
fn open_working_file(shell: &mut Shell, path: &Path, kind: Kind) -> Result<(), CommandError> {
    let metadata = path.symlink_metadata().map_err(|error| {
        if kind == Kind::Deleted && error.kind() == std::io::ErrorKind::NotFound {
            CommandError::failed("This deleted file has no working copy to open")
        } else {
            CommandError::failed(format!("Cannot open {}: {error}", path.display()))
        }
    })?;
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
    )
}

/// Finds the project of a deleted row so its context actions use that project.
pub(crate) fn deleted_project(id: &str) -> Option<&str> {
    let (project, row) = id.split_once('/')?;
    row.starts_with(DELETED).then_some(project)
}

#[cfg(test)]
mod tests {
    use retrowork_platform::{Platform, ViewTarget};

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
            .find(|row| row.label.starts_with(&format!("{} [", file.display())))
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
        let dispatch = |platform: &mut Platform| {
            platform.execute(
                &CommandId::literal(retrowork_platform::core::COMMAND_CLEAR_OUTPUT),
                None,
            )
        };
        open_working_file(platform.shell_mut(), &file, Kind::Modified).unwrap();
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

        open_working_file(platform.shell_mut(), &file, Kind::Modified).unwrap();
        dispatch(&mut platform).unwrap();
        assert_eq!(
            platform.shell().active_document().unwrap().resource,
            file.to_str().unwrap()
        );
        retrowork_editor::open_source_file(platform.shell_mut(), &target);
        dispatch(&mut platform).unwrap();
        open_working_file(platform.shell_mut(), &file, Kind::Modified).unwrap();
        dispatch(&mut platform).unwrap();

        open_working_file(platform.shell_mut(), &file, Kind::Modified).unwrap();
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
            id: navigation::file_id(Path::new(path)),
            label: "file.txt".into(),
            is_folder: false,
            expanded: false,
            children: Vec::new(),
        };
        let mut outer = vec![leaf("nested/file.txt")];
        let mut inner = vec![leaf("file.txt")];
        git_service.decorate(&root, &mut outer);
        git_service.decorate(&nested, &mut inner);
        assert_eq!(
            outer
                .iter()
                .map(|node| node.label.as_str())
                .collect::<Vec<_>>(),
            ["file.txt [Added]", "nested/parent-only.txt [Deleted]"]
        );
        assert_eq!(
            inner
                .iter()
                .map(|node| node.label.as_str())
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
