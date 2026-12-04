//! Search Results commands, document state and background delivery.

use crate::scan::{self, Counts, Job, Limit, ProjectScan, Update};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, DocumentFactory,
    DocumentKind, MenuId, ModuleResource, NativeModel, NativeValue, OpenedDocument, Shell,
    TextPoint, ViewContent, ViewEvent, ViewProvider,
};
use retrowork_projects::ProjectWorkspace;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
};

pub use crate::scan::{FileHits, Hit};

/// Document kind of the singleton Search Results tab.
pub const DOCUMENT_SEARCH: &str = "finder.text-search";
/// Opens Search Results and focuses the query.
pub const COMMAND_SEARCH: &str = "finder.find-in-projects";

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
    pub query: String,
    pub include: String,
    pub exclude: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub all_projects: bool,
    pub include_generated: bool,
}

/// State drawn in the Search Results document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResults {
    /// Changes when the menu or shortcut asks to focus the query.
    pub focus: u64,
    /// Identifies the displayed result set.
    pub generation: u64,
    pub files: Rc<Vec<Arc<FileHits>>>,
    pub summary: String,
}

impl NativeModel for SearchResults {
    type Event = SearchEvent;
}

/// Actions from the Search Results controls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchEvent {
    Start(SearchOptions),
    Stop,
    Open {
        generation: u64,
        path: PathBuf,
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
    let command = CommandId::literal(COMMAND_SEARCH);
    cx.command(command.clone(), "Find in Projects", move |cx| {
        let mut state = search.0.state.borrow_mut();
        state.focus += 1;
        cx.shell
            .open_document(DocumentKind::literal(DOCUMENT_SEARCH), "results");
        Ok(())
    })?;
    cx.key_binding("ctrl-shift-f", command.clone(), None)?;
    cx.menu_item(
        MenuId::literal(retrowork_editor::MENU_EDIT),
        "find-in-projects",
        "Find in Projects",
        command,
        None,
        20,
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
}

impl State {
    fn stop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Relaxed);
            self.message = "Stopped".into();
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
                self.message = match limit {
                    None => "Search complete",
                    Some(Limit::Matches) => "Result limit reached (1,000 matches)",
                    Some(Limit::Memory) => "Result memory limit reached (2 MiB)",
                }
                .into();
            }
            Update::Error(error) => {
                self.cancel = None;
                self.message = error;
            }
        }
    }

    fn summary(&self) -> String {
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

    fn start(&self, options: SearchOptions, cx: &CommandContext<'_>) {
        let mut state = self.0.state.borrow_mut();
        state.stop();
        state.generation += 1;
        state.files = Rc::default();
        state.counts = Counts::default();
        state.roots.clear();
        let projects = self.selected_projects(options.all_projects);
        if projects.is_empty() {
            state.message = "No project is open in this scope".into();
            return;
        }
        let buffers = match snapshots(cx.shell, &projects) {
            Ok(buffers) => buffers,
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
        let State { files, roots, .. } = &mut *state;
        if files.iter().any(|file| !roots.contains_key(&file.root)) {
            Rc::make_mut(files).retain(|file| roots.contains_key(&file.root));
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
}

/// Capture cheap, immutable snapshots on the UI thread. Conversion happens in the worker.
fn snapshots(
    shell: &Shell,
    projects: &[ProjectScan],
) -> Result<HashMap<PathBuf, Option<ropey::Rope>>, String> {
    let mut buffers = HashMap::new();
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
        buffers.insert(path, text);
    }
    Ok(buffers)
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
        }))
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::Native(event) = event {
            match event.get::<SearchEvent>() {
                Some(SearchEvent::Start(options)) => self.start(options.clone(), cx),
                Some(SearchEvent::Stop) => self.0.state.borrow_mut().stop(),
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
                hits: vec![Hit {
                    point: TextPoint::default(),
                    preview: name.into(),
                }],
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
