//! Search Results commands, document state and background delivery.

use crate::replace::{Pending, Replace, SessionVersions};
use crate::scan::{self, Counts, Job, Limit, ProjectScan, Update};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DocumentFactory, DocumentKind, MenuId, ModuleResource, NativeModel, NativeValue,
    OpenedDocument, Shell, TextPoint, ViewContent, ViewEvent, ViewProvider,
    workspace_edit::{DiskCompletion, EditError, WorkspaceEdit},
};
use retrowork_projects::ProjectWorkspace;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool,
            Ordering::{Acquire, Relaxed},
        },
        mpsc,
    },
};

pub use crate::replace::Review;
pub use crate::scan::{FileHits, Hit};

/// Document kind of the singleton Search Results tab.
pub const DOCUMENT_SEARCH: &str = "finder.text-search";
/// Opens Search Results and focuses the query.
pub const COMMAND_SEARCH: &str = "finder.find-in-projects";
/// Opens Search Results with a replacement field.
pub const COMMAND_REPLACE: &str = "finder.replace-in-projects";
/// Reverses the most recent project replacement as one edit.
pub const COMMAND_UNDO_REPLACE: &str = "finder.undo-project-replacement";

/// Maximum UTF-8 bytes in each search field.
pub const FIELD_BYTES: usize = 4_096;
/// Feedback for an edit or submitted field that exceeds the shared limit.
pub const FIELD_LIMIT_MESSAGE: &str = "Search text and each glob field are limited to 4,096 bytes";

type BeforeDelivery = dyn Fn(usize) -> bool + Send + Sync;

/// Installs an automation hook before the first scan. It runs on the worker
/// after cancellation was checked, with the zero-based update number for that job.
/// Returning true records that the corresponding delivery was processed by the UI.
pub fn observe_delivery(
    services: &retrowork_platform::Services,
    hook: impl Fn(usize) -> bool + Send + Sync + 'static,
) {
    if let Some(search) = services.get::<Search>() {
        search.0.state.borrow_mut().before_delivery = Some(Arc::new(hook));
    }
}

/// Search options captured when the user submits the form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// The text or pattern to find.
    pub query: String,
    /// Glob patterns that restrict the files searched; empty searches all.
    pub include: String,
    /// Glob patterns of files to skip.
    pub exclude: String,
    /// Whether `query` is a regular expression.
    pub regex: bool,
    /// Whether letter case must match.
    pub case_sensitive: bool,
    /// Whether a match must be a whole word.
    pub whole_word: bool,
    /// Whether to search every open project rather than the selected one.
    pub all_projects: bool,
    /// Whether generated files are searched too.
    pub include_generated: bool,
}

/// State drawn in the Search Results document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResults {
    /// Changes when focus should return to the query or replacement field.
    pub focus: u64,
    /// Identifies the displayed result set.
    pub generation: u64,
    /// Files with matches, in display order.
    pub files: Rc<Vec<Arc<FileHits>>>,
    /// One line describing the outcome, such as the match count.
    pub summary: String,
    /// Whether to show the replacement form.
    pub replacing: bool,
    /// The currently reviewable selection, if the scan completed.
    pub review: Option<Rc<Review>>,
    /// Files skipped by the last confirmation and the reasons.
    pub skipped: Rc<Vec<String>>,
    /// A transaction is waiting for disk I/O.
    pub editing: bool,
}

impl NativeModel for SearchResults {
    type Event = SearchEvent;
}

/// Actions from the Search Results controls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchEvent {
    /// Search with these options.
    Start(SearchOptions),
    /// Search and show what replacing matches with the text would change.
    Preview(SearchOptions, String),
    /// The query or replacement field changed.
    InputsChanged,
    /// Stop the running search.
    Stop,
    /// Include or exclude a file or one match in the replacement.
    Include {
        /// The result set the choice refers to; stale choices are ignored.
        generation: u64,
        /// The file the choice applies to.
        path: PathBuf,
        /// Index of the match in the file; `None` means the whole file.
        hit: Option<usize>,
        /// Whether the target is replaced.
        include: bool,
    },
    /// Carry out the previewed replacement of the given result set.
    Apply(u64),
    /// Discard the preview of the given result set.
    Cancel(u64),
    /// Open a match in the editor.
    Open {
        /// The result set the match belongs to.
        generation: u64,
        /// The file to open.
        path: PathBuf,
        /// Where the match starts.
        point: TextPoint,
    },
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let search = Search(Rc::new(Inner {
        workspace,
        state: RefCell::new(State::default()),
    }));
    search.0.workspace.observe_configurations(
        cx,
        Rc::new({
            let search = Rc::downgrade(&search.0);
            move |_| {
                if let Some(inner) = search.upgrade() {
                    Search(inner).prune_closed();
                }
            }
        }),
    )?;
    cx.document_factory(
        DocumentKind::literal(DOCUMENT_SEARCH),
        Rc::new(search.clone()),
    )?;
    cx.manage(Rc::new(search.clone()));
    cx.provide(Rc::new(search.clone()))?;
    for (id, key, title, replacing, order) in [
        (
            COMMAND_SEARCH,
            "ctrl-shift-f",
            "Find in Projects",
            false,
            210,
        ),
        (
            COMMAND_REPLACE,
            "ctrl-shift-h",
            "Replace in Projects",
            true,
            211,
        ),
    ] {
        let command = CommandId::literal(id);
        let search = search.clone();
        cx.command(command.clone(), title, move |cx| {
            search.show(replacing, cx.shell);
            Ok(())
        })?;
        cx.key_binding(key, command.clone(), None)?;
        cx.menu_item(
            MenuId::literal(retrowork_editor::MENU_EDIT),
            id.strip_prefix("finder.").expect("finder command"),
            title,
            command,
            None,
            order,
        )?;
    }
    let undo = CommandId::literal(COMMAND_UNDO_REPLACE);
    let availability = search.clone();
    cx.register_command(
        CommandDefinition::new(undo.clone(), "Undo Project Replacement", move |cx| {
            search.undo(cx)
        })
        .available_when(move |_, _, _| {
            let state = availability.0.state.borrow();
            if state.replace.running() {
                return Err("A project replacement is in progress".into());
            }
            if state.replace.last.is_none() {
                return Err("There is no project replacement to undo".into());
            }
            Ok(())
        }),
    )?;
    cx.menu_item(
        MenuId::literal(retrowork_editor::MENU_EDIT),
        "undo-project-replacement",
        "Undo Project Replacement",
        undo,
        None,
        212,
    )?;
    cx.command_keywords(
        &CommandId::literal(COMMAND_SEARCH),
        &["search", "grep", "text in files"],
    )
}

struct Inner {
    workspace: Rc<ProjectWorkspace>,
    state: RefCell<State>,
}

#[derive(Clone)]
struct Search(Rc<Inner>);

#[derive(Default)]
struct State {
    focus: u64,
    generation: u64,
    worker: Option<Worker>,
    before_delivery: Option<Arc<BeforeDelivery>>,
    cancel: Option<Arc<AtomicBool>>,
    roots: HashMap<PathBuf, Arc<AtomicBool>>,
    files: Rc<Vec<Arc<FileHits>>>,
    counts: Counts,
    message: String,
    replacing: bool,
    replacing_scan: bool,
    replace: Replace,
}

impl State {
    fn stop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Relaxed);
            self.message = "Stopped".into();
            self.replace.versions.clear();
        }
    }

    fn deliver(&mut self, generation: u64, update: Update) {
        if self.generation != generation || self.cancel.is_none() {
            return;
        }
        match update {
            Update::Results(mut batch, counts) => {
                batch.retain(|file| self.roots.contains_key(&file.root));
                Rc::make_mut(&mut self.files).extend(batch);
                self.counts = counts;
            }
            Update::Done(limit) => {
                self.cancel = None;
                if self.replacing_scan && limit.is_none() && !self.files.is_empty() {
                    Rc::make_mut(&mut self.files).sort_by(|a, b| a.path.cmp(&b.path));
                    self.replace.review = Some(Rc::default());
                } else {
                    self.replace.versions.clear();
                }
                self.message = match limit {
                    None => "Search complete",
                    Some(Limit::Matches) => "Result limit reached (1,000 matches)",
                    Some(Limit::Memory) => "Result memory limit reached (2 MiB)",
                    Some(Limit::Utf8) => "The pattern or replacement splits a UTF-8 character",
                    Some(Limit::Files) => "Replacement file limit reached (128 files)",
                }
                .into();
            }
            Update::Error(error) => {
                self.cancel = None;
                self.message = error;
                self.replace.versions.clear();
            }
        }
    }

    fn summary(&self) -> String {
        if let Some(feedback) = &self.replace.feedback {
            return feedback.clone();
        }
        if self.generation == 0 {
            return "Enter text to search the open projects".into();
        }
        let matches: usize = self.files.iter().map(|file| file.hits.len()).sum();
        format!(
            "{} · {matches} {} in {} {} · {} binary, {} oversized, {} unreadable",
            self.message,
            if matches == 1 { "match" } else { "matches" },
            self.files.len(),
            if self.files.len() == 1 {
                "file"
            } else {
                "files"
            },
            self.counts.binary,
            self.counts.oversized,
            self.counts.unreadable
        )
    }
}

/// Only the latest pending job waits behind the one running scan.
struct Worker {
    pending: Arc<Mutex<Option<(u64, Job)>>>,
    wake: mpsc::SyncSender<()>,
}

impl Worker {
    fn new(
        inbox: retrowork_platform::Inbox,
        before_delivery: Option<Arc<BeforeDelivery>>,
    ) -> std::io::Result<Self> {
        let pending = Arc::new(Mutex::new(None::<(u64, Job)>));
        let jobs = pending.clone();
        let (wake, receive) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("project-search".into())
            .spawn(move || {
                while receive.recv().is_ok() {
                    let next = jobs.lock().expect("project search job slot").take();
                    if let Some((generation, job)) = next {
                        let cancelled = job.cancelled.clone();
                        let mut index = 0;
                        job.run(|update| {
                            if cancelled.load(Relaxed) {
                                return;
                            }
                            let observed = before_delivery.as_ref().is_some_and(|hook| hook(index));
                            index += 1;
                            if inbox
                                .post_blocking(Box::new(move |cx| {
                                    if let Some(search) = cx.services.get::<Search>() {
                                        search.0.state.borrow_mut().deliver(generation, update);
                                        if observed {
                                            cx.shell
                                                .trace_mut()
                                                .record("project-search.delivery", "released");
                                        }
                                    }
                                }))
                                .is_err()
                            {
                                cancelled.store(true, Relaxed);
                            }
                        });
                    }
                }
            })?;
        Ok(Self { pending, wake })
    }

    fn submit(&self, generation: u64, job: Job) {
        *self.pending.lock().expect("project search job slot") = Some((generation, job));
        let _ = self.wake.try_send(());
    }
}

impl Search {
    fn show(&self, replacing: bool, shell: &mut Shell) {
        let mut state = self.0.state.borrow_mut();
        state.focus += 1;
        if state.replacing && !replacing {
            state.discard_preview();
        }
        state.replacing = replacing;
        shell.open_document(DocumentKind::literal(DOCUMENT_SEARCH), "results");
    }

    fn selected_projects(&self, all: bool) -> Vec<ProjectScan> {
        let current = self.0.workspace.project();
        self.0
            .workspace
            .open_projects()
            .into_iter()
            .filter(|project| {
                all || current
                    .as_ref()
                    .is_some_and(|current| current.root == project.root)
            })
            .map(|project| ProjectScan {
                libraries: self.0.workspace.library_roots(&project.root),
                project,
                closed: Arc::default(),
            })
            .collect()
    }

    fn start(&self, options: SearchOptions, replacement: Option<String>, cx: &CommandContext<'_>) {
        let mut state = self.0.state.borrow_mut();
        if state.replace.running() {
            return;
        }
        state.stop();
        state.generation += 1;
        state.files = Rc::default();
        state.counts = Counts::default();
        state.roots.clear();
        state.replacing_scan = replacement.is_some();
        state.replace.clear_preview();
        state.replace.skipped = Rc::default();
        if replacement
            .as_ref()
            .is_some_and(|text| text.len() > FIELD_BYTES)
        {
            state.message = "Replacement text is limited to 4,096 bytes".into();
            return;
        }
        let projects = self.selected_projects(options.all_projects);
        if projects.is_empty() {
            state.message = "No project is open in this scope".into();
            return;
        }
        let buffers = match snapshots(cx.shell, &projects, replacement.is_some()) {
            Ok((buffers, versions)) => {
                state.replace.versions = versions;
                buffers
            }
            Err(message) => {
                state.message = message;
                return;
            }
        };
        if state.worker.is_none() {
            match Worker::new(cx.services.inbox(), state.before_delivery.clone()) {
                Ok(worker) => state.worker = Some(worker),
                Err(error) => {
                    state.message = format!("Cannot start search: {error}");
                    return;
                }
            }
        }
        state.roots.extend(
            projects
                .iter()
                .map(|scan| (scan.project.root.clone(), scan.closed.clone())),
        );
        let cancelled = Arc::new(AtomicBool::new(false));
        state.cancel = Some(cancelled.clone());
        state.message = "Searching…".into();
        state
            .worker
            .as_ref()
            .expect("search worker started")
            .submit(
                state.generation,
                Job {
                    options,
                    projects,
                    buffers,
                    cancelled,
                    replacement,
                },
            );
    }

    /// Closing a project invalidates its scan and results even if the same root opens again.
    fn prune_closed(&self) {
        let open = self.0.workspace.open_projects();
        let mut state = self.0.state.borrow_mut();
        state.roots.retain(|root, closed| {
            let keep = open.iter().any(|project| &project.root == root);
            if !keep {
                closed.store(true, Relaxed);
            }
            keep
        });
        let State {
            files,
            roots,
            replace,
            ..
        } = &mut *state;
        if files.iter().any(|file| !roots.contains_key(&file.root)) {
            Rc::make_mut(files).retain(|file| roots.contains_key(&file.root));
            replace
                .versions
                .retain(|path, _| roots.keys().any(|root| path.starts_with(root)));
        }
    }

    fn open(
        &self,
        generation: u64,
        path: &std::path::Path,
        point: TextPoint,
        cx: &mut CommandContext<'_>,
    ) {
        let state = self.0.state.borrow();
        if state.generation == generation
            && state.files.iter().any(|file| {
                file.path == path
                    && state.roots.contains_key(&file.root)
                    && file.hits.iter().any(|hit| hit.point == point)
            })
        {
            retrowork_editor::open_search_match(cx.shell, path, point);
        }
    }

    fn apply(&self, generation: u64, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut state = self.0.state.borrow_mut();
        if state.generation != generation
            || state.replace.review.is_none()
            || state.replace.running()
        {
            return Ok(());
        }
        let files = state.files.clone();
        let (edit, roots) = state
            .replace
            .plan(&files, cx.shell)
            .map_err(|error| CommandError::failed(error.to_string()))?;
        let roots = roots
            .into_iter()
            .map(|root| {
                let closed = state.roots[&root].clone();
                (root, closed)
            })
            .collect();
        state.discard_preview();
        if edit.is_empty() {
            state.report(cx.shell, "No changes to apply");
            return Ok(());
        }
        drop(state);
        self.execute(edit, true, roots, cx);
        Ok(())
    }

    fn undo(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let edit = {
            let mut state = self.0.state.borrow_mut();
            let edit =
                state.replace.last.take().ok_or_else(|| {
                    CommandError::failed("There is no project replacement to undo")
                })?;
            state.discard_preview();
            state.replace.skipped = Rc::default();
            edit
        };
        self.execute(edit, false, Vec::new(), cx);
        Ok(())
    }

    fn execute(
        &self,
        edit: WorkspaceEdit,
        forward: bool,
        roots: Vec<(PathBuf, Arc<AtomicBool>)>,
        cx: &mut CommandContext<'_>,
    ) {
        self.0.state.borrow_mut().report(
            cx.shell,
            if forward {
                "Applying project replacement…"
            } else {
                "Undoing project replacement…"
            },
        );
        let started = edit.prepare(cx.shell, forward).and_then(|job| {
            job.spawn_replacement(
                cx.services.inbox(),
                move |skipped, cx| {
                    let search = cx.services.get::<Search>()?;
                    let mut state = search.0.state.borrow_mut();
                    let pending = state.replace.pending.as_mut()?;
                    let result = pending
                        .edit
                        .accept_replacement_preflight(cx.shell, forward, skipped);
                    if let Ok(skipped) = &result
                        && !skipped.is_empty()
                    {
                        Rc::make_mut(&mut state.replace.skipped)
                            .extend(skipped.iter().map(ToString::to_string));
                        state.report(cx.shell, "Applying project replacement…");
                    }
                    Some(result)
                },
                move |cx, published| {
                    let search = cx.services.get::<Search>()?;
                    let mut state = search.0.state.borrow_mut();
                    let pending = state.replace.pending.as_mut()?;
                    if let Some((path, _)) = pending
                        .roots
                        .iter()
                        .find(|(_, closed)| closed.load(Relaxed))
                    {
                        return Some(Err(EditError::at(
                            path,
                            "the project closed during replacement",
                        )));
                    }
                    Some(pending.edit.commit_buffers(cx.shell, forward, published))
                },
                move |result, cx| {
                    if let Some(search) = cx.services.get::<Search>() {
                        search.finish(result, forward, cx.shell);
                    }
                },
            )
            .map_err(|error| EditError::at(std::path::Path::new("project replacement"), error))
        });
        let mut state = self.0.state.borrow_mut();
        match started {
            Ok(worker) => {
                state.replace.pending = Some(Pending {
                    edit,
                    roots,
                    _worker: worker,
                });
            }
            Err(error) => state.completed(edit, forward, Err(error), cx.shell),
        }
    }

    fn finish(&self, result: DiskCompletion, forward: bool, shell: &mut Shell) {
        let mut state = self.0.state.borrow_mut();
        if let Some(mut pending) = state.replace.pending.take() {
            let result = pending.edit.finish(result, shell);
            state.completed(pending.edit, forward, result, shell);
        }
    }
}

impl State {
    fn report(&mut self, shell: &mut Shell, message: &str) {
        let message = if self.replace.skipped.is_empty() {
            message.to_owned()
        } else {
            format!("{message} · {} skipped", self.replace.skipped.len())
        };
        shell.set_status(&message);
        self.replace.feedback = Some(message);
    }

    fn completed(
        &mut self,
        edit: WorkspaceEdit,
        forward: bool,
        result: Result<usize, EditError>,
        shell: &mut Shell,
    ) {
        let files = |count| if count == 1 { "file" } else { "files" };
        let message = match result {
            Ok(0) if forward => "No changes to apply".to_owned(),
            Ok(count) if forward => {
                self.replace.last = Some(edit);
                format!("Applied project replacement in {count} {}", files(count))
            }
            Ok(count) => format!("Undid project replacement in {count} {}", files(count)),
            Err(error) if forward => {
                format!("Cannot apply project replacement: {error}. Preview again before retrying.")
            }
            Err(error) => {
                self.replace.last = Some(edit);
                format!("Cannot undo project replacement: {error}")
            }
        };
        self.report(shell, &message);
    }

    fn discard_preview(&mut self) {
        if self.replace.review.is_some() {
            // The focused preview button disappears. Focus the search form again.
            self.focus += 1;
        }
        self.invalidate_preview();
    }

    fn invalidate_preview(&mut self) {
        if self.replacing_scan {
            self.stop();
            self.generation += 1;
            self.files = Rc::default();
            self.counts = Counts::default();
            self.replacing_scan = false;
            self.message = "Preview discarded".into();
        }
        self.replace.clear_preview();
    }
}

/// Capture cheap, immutable snapshots on the UI thread. Conversion happens in the worker.
fn snapshots(
    shell: &Shell,
    projects: &[ProjectScan],
    replacing: bool,
) -> Result<(HashMap<PathBuf, Option<ropey::Rope>>, SessionVersions), String> {
    let mut buffers = HashMap::new();
    let mut versions = HashMap::new();
    let mut bytes = 0;
    for document in shell.documents() {
        let Some(session) = document.provider.session() else {
            continue;
        };
        let Some(path) = session.backing_path() else {
            continue;
        };
        if !projects
            .iter()
            .any(|scan| path.starts_with(&scan.project.root))
        {
            continue;
        }
        let text = session.text();
        // Oversized documents are counted without reading or retaining their text.
        let text = (text.len() <= retrowork_editor::MAX_SOURCE_BYTES as usize).then_some(text);
        bytes += text.as_ref().map_or(0, ropey::Rope::len);
        if bytes > scan::BUFFER_BYTES {
            return Err(
                "Open buffer memory limit reached (32 MiB). Try a narrower project scope.".into(),
            );
        }
        if replacing && text.is_some() {
            versions.insert(
                path.clone(),
                (
                    document.id,
                    session.revision(),
                    session.baseline().load(Acquire),
                ),
            );
        }
        buffers.insert(path, text);
    }
    Ok((buffers, versions))
}

impl ModuleResource for Search {
    fn shutdown(&self) {
        let mut state = self.0.state.borrow_mut();
        state.stop();
        state.worker.take();
    }
}

impl DocumentFactory for Search {
    fn open(&self, _: &str, _: &mut CommandContext<'_>) -> Result<OpenedDocument, CommandError> {
        Ok(OpenedDocument {
            title: "Search Results".into(),
            provider: Rc::new(self.clone()),
        })
    }
}

impl ViewProvider for Search {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        ViewContent::Native(NativeValue::new(SearchResults {
            focus: state.focus,
            generation: state.generation,
            files: state.files.clone(),
            summary: state.summary(),
            replacing: state.replacing,
            review: state.replace.review.clone(),
            skipped: state.replace.skipped.clone(),
            editing: state.replace.running(),
        }))
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::Native(event) = event {
            match event.get::<SearchEvent>() {
                Some(SearchEvent::Start(options)) => self.start(options.clone(), None, cx),
                Some(SearchEvent::Preview(options, text)) => {
                    self.start(options.clone(), Some(text.clone()), cx)
                }
                Some(SearchEvent::Stop) => self.0.state.borrow_mut().stop(),
                Some(SearchEvent::InputsChanged) => {
                    let mut state = self.0.state.borrow_mut();
                    if state.replacing_scan {
                        state.invalidate_preview();
                    }
                }
                Some(SearchEvent::Include {
                    generation,
                    path,
                    hit,
                    include,
                }) => {
                    let mut state = self.0.state.borrow_mut();
                    if state.generation == *generation
                        && let Some(file) =
                            state.files.iter().find(|file| file.path == *path).cloned()
                        && let Some(review) = state.replace.review.as_mut()
                    {
                        Rc::make_mut(review).set_included(&file, *hit, *include);
                    }
                }
                Some(SearchEvent::Apply(generation)) => self.apply(*generation, cx)?,
                Some(SearchEvent::Cancel(generation)) => {
                    let mut state = self.0.state.borrow_mut();
                    if state.generation == *generation && !state.replace.running() {
                        state.discard_preview();
                    }
                }
                Some(SearchEvent::Open {
                    generation,
                    path,
                    point,
                }) => self.open(*generation, path, *point, cx),
                None => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active_search(root: &std::path::Path, generation: u64) -> State {
        State {
            generation,
            cancel: Some(Arc::default()),
            roots: HashMap::from([(root.to_owned(), Arc::default())]),
            message: "Searching…".into(),
            ..State::default()
        }
    }

    fn batch(root: &std::path::Path, name: &str, counts: Counts) -> Update {
        Update::Results(
            vec![Arc::new(FileHits {
                root: root.to_owned(),
                project: "project".into(),
                path: root.join(name),
                kind: retrowork_platform::RowKind::File,
                hits: vec![Hit {
                    point: TextPoint::default(),
                    preview: name.into(),
                    replacement: None,
                }],
                replacement: None,
            })],
            counts,
        )
    }

    #[test]
    fn an_active_replacement_ignores_old_batches_and_completion() {
        let root = PathBuf::from("/project");
        let mut replacement = active_search(&root, 2);
        replacement.deliver(
            1,
            batch(
                &root,
                "old",
                Counts {
                    binary: 3,
                    ..Counts::default()
                },
            ),
        );
        assert!(replacement.files.is_empty());
        assert_eq!(replacement.counts, Counts::default());
        replacement.deliver(1, Update::Done(Some(Limit::Matches)));
        assert_eq!(replacement.message, "Searching…");
        assert!(replacement.cancel.is_some());

        replacement.deliver(2, batch(&root, "new", Counts::default()));
        replacement.deliver(2, Update::Done(None));
        assert_eq!(replacement.message, "Search complete");
        assert_eq!(replacement.files.len(), 1);
        assert_eq!(replacement.files[0].path, root.join("new"));
    }

    #[test]
    fn changing_replacement_inputs_cancels_delivery_of_the_old_preview() {
        let root = PathBuf::from("/project");
        let mut state = active_search(&root, 1);
        state.replacing_scan = true;
        let cancel = state.cancel.as_ref().unwrap().clone();
        state.deliver(1, batch(&root, "accepted", Counts::default()));
        state.invalidate_preview();
        assert!(cancel.load(Relaxed));
        state.deliver(1, batch(&root, "late", Counts::default()));
        state.deliver(1, Update::Done(None));
        assert!(state.files.is_empty());
        assert!(state.replace.review.is_none());
    }

    #[test]
    fn stop_preserves_accepted_hits_and_ignores_late_updates_for_the_same_generation() {
        let root = PathBuf::from("/project");
        let mut state = active_search(&root, 1);
        let cancel = state.cancel.as_ref().unwrap().clone();
        state.deliver(1, batch(&root, "accepted", Counts::default()));
        state.stop();
        assert!(cancel.load(Relaxed));
        state.deliver(
            1,
            batch(
                &root,
                "late",
                Counts {
                    unreadable: 1,
                    ..Counts::default()
                },
            ),
        );
        state.deliver(1, Update::Done(None));
        assert_eq!(state.message, "Stopped");
        assert_eq!(state.counts, Counts::default());
        assert_eq!(state.files.len(), 1);
        assert_eq!(state.files[0].path, root.join("accepted"));
    }
}
