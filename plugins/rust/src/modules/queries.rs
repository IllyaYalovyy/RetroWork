//! Runs Cargo-scoped queries against a reusable workspace revision.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use retrowork_language_server::{WorkspaceAnalysis, path_of};
use retrowork_platform::{
    Inbox, Shell, ShutdownWorker,
    task::{Cancellation, Process},
};
use retrowork_projects::{BuildConfiguration, SourceTreeTarget};

use crate::{ModuleAnalysis, ModuleAnalysisError, ModuleDeclaration, module_analysis::Declaration};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QueryKind {
    Children,
    Inactive,
}

#[derive(Clone)]
pub(super) struct Query {
    pub root: PathBuf,
    pub revision: WorkspaceAnalysis,
    pub configuration: Option<BuildConfiguration>,
}

pub(super) struct Answer {
    /// The file of the inactive module that was asked about.
    pub inactive_file: Option<PathBuf>,
    pub declarations: Vec<ModuleDeclaration>,
    pub digests: BTreeMap<PathBuf, String>,
}

pub(super) type Pending<T> = Arc<Mutex<Option<Result<T, ModuleAnalysisError>>>>;
type Overlays = Arc<BTreeMap<PathBuf, String>>;
type Work = Box<dyn FnOnce(&WorkerState, &mut VecDeque<Workspace>) + Send>;

pub(super) struct Queries {
    sender: Option<mpsc::SyncSender<Work>>,
    thread: Option<thread::JoinHandle<()>>,
    state: Arc<WorkerState>,
    overlays: Option<(PathBuf, WorkspaceAnalysis, Overlays)>,
}

impl Queries {
    /// Starts the background queue. It runs the program at `worker` to load
    /// workspaces. The queue wakes the platform through the
    /// inbox when a query finishes.
    pub fn new(inbox: Inbox, worker: PathBuf) -> std::io::Result<Self> {
        let (sender, queue) = mpsc::sync_channel::<Work>(super::MAX_BUSY_TARGETS);
        let state = Arc::new(WorkerState {
            worker,
            cancellation: Cancellation::default(),
            processes: Mutex::default(),
        });
        let worker_state = Arc::clone(&state);
        let thread = thread::Builder::new()
            .name("project-module-queries".into())
            .spawn(move || {
                let mut snapshots = VecDeque::new();
                while !worker_state.cancellation.is_cancelled() {
                    let work = match queue.recv_timeout(Duration::from_secs(30)) {
                        Ok(work) => work,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            snapshots.clear();
                            worker_state.clear();
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    work(&worker_state, &mut snapshots);
                    if worker_state.cancellation.is_cancelled()
                        || inbox.post_blocking(Box::new(|_| {})).is_err()
                    {
                        break;
                    }
                }
                worker_state.clear();
            })?;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
            state,
            overlays: None,
        })
    }

    /// Closes the queue and signals the analyzer process to stop. Returns the
    /// cleanup handle once so the caller can wait off the UI thread.
    pub fn shutdown(&mut self) -> Option<ShutdownWorker> {
        self.state.cancellation.cancel();
        self.sender.take();
        self.overlays.take();
        for process in self.state.processes.lock().unwrap().values() {
            process.request_kill();
        }
        self.thread.take().map(Into::into)
    }

    /// Queues a query with unsaved source text from its workspace revision.
    /// Returns immediately with an error when the queue is full or closed.
    pub fn submit<T: Send + 'static>(
        &mut self,
        query: Query,
        shell: &Shell,
        execute: impl FnOnce(&mut ModuleAnalysis) -> Result<T, ModuleAnalysisError> + Send + 'static,
    ) -> Result<Pending<T>, String> {
        let overlays = if let Some((root, revision, overlays)) = &self.overlays
            && root == &query.root
            && *revision == query.revision
        {
            Arc::clone(overlays)
        } else {
            let overlays = Arc::new(
                shell
                    .documents()
                    .iter()
                    .filter_map(|doc| {
                        let session = doc.provider.analysis_session()?;
                        let path = session.backing_path()?;
                        ((path.starts_with(&query.root)
                            || shell.dependency_workspace(&path) == Some(query.root.as_path()))
                            && session.status().dirty)
                            .then(|| (path, session.text().to_string()))
                    })
                    .collect(),
            );
            self.overlays = Some((query.root.clone(), query.revision, Arc::clone(&overlays)));
            overlays
        };
        let reply = Pending::<T>::default();
        let destination = reply.clone();
        self.sender
            .as_ref()
            .ok_or("Cargo module analysis is closed")?
            .try_send(Box::new(move |state, snapshots| {
                if Arc::strong_count(&destination) > 1 {
                    let response = answer(state, snapshots, query, &overlays, execute);
                    *destination.lock().unwrap() = Some(response);
                }
            }))
            .map_err(|_| "Cargo module analysis is busy or unavailable".to_owned())?;
        Ok(reply)
    }
}

struct WorkerState {
    worker: PathBuf,
    cancellation: Cancellation,
    processes: Mutex<BTreeMap<PathBuf, Process>>,
}

impl WorkerState {
    fn clear(&self) {
        let processes = std::mem::take(&mut *self.processes.lock().unwrap());
        drop(processes);
    }

    fn retire(&self, root: &Path) {
        let process = self.processes.lock().unwrap().remove(root);
        drop(process);
    }

    fn started(&self, root: &Path, process: &Process) {
        let mut running = self.processes.lock().unwrap();
        if self.cancellation.is_cancelled() {
            process.request_kill();
        } else {
            running.insert(root.to_owned(), process.clone());
        }
    }
}

struct Workspace {
    root: PathBuf,
    revision: WorkspaceAnalysis,
    configuration: Option<BuildConfiguration>,
    analysis: ModuleAnalysis,
}

// Retain the two most recently queried workspaces. A single dispatcher owns
// the cache and the analysis revision is published only after its overlay ack.
const MAX_SNAPSHOTS: usize = 2;

fn answer<T>(
    state: &WorkerState,
    cache: &mut VecDeque<Workspace>,
    query: Query,
    overlays: &BTreeMap<PathBuf, String>,
    execute: impl FnOnce(&mut ModuleAnalysis) -> Result<T, ModuleAnalysisError>,
) -> Result<T, ModuleAnalysisError> {
    let mut snapshot = match cache
        .iter()
        .position(|entry| entry.root == query.root)
        .and_then(|index| cache.remove(index))
    {
        Some(snapshot)
            if snapshot.revision == query.revision
                && snapshot.configuration == query.configuration =>
        {
            snapshot
        }
        old => {
            drop(old);
            state.retire(&query.root);
            if cache.len() == MAX_SNAPSHOTS
                && let Some(old) = cache.pop_front()
            {
                let root = old.root.clone();
                drop(old);
                state.retire(&root);
            }
            match load(state, &query, overlays) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    state.retire(&query.root);
                    return Err(error);
                }
            }
        }
    };
    let result = execute(&mut snapshot.analysis);
    if matches!(result, Err(ModuleAnalysisError::Stopped(_))) {
        let root = snapshot.root.clone();
        drop(snapshot);
        state.retire(&root);
    } else {
        cache.push_back(snapshot);
    }
    result
}

fn load(
    state: &WorkerState,
    query: &Query,
    overlays: &BTreeMap<PathBuf, String>,
) -> Result<Workspace, ModuleAnalysisError> {
    let mut analysis = ModuleAnalysis::load_managed(
        &state.worker,
        &query.root,
        query.configuration.as_ref(),
        &state.cancellation,
        |process| state.started(&query.root, process),
    )?;
    if !overlays.is_empty() {
        analysis.overlays(overlays)?;
    }
    Ok(Workspace {
        root: query.root.clone(),
        revision: query.revision,
        configuration: query.configuration.clone(),
        analysis,
    })
}

pub(super) fn module_rows(
    analysis: &mut ModuleAnalysis,
    target: &SourceTreeTarget,
    kind: QueryKind,
    path: Vec<Declaration>,
) -> Result<Answer, ModuleAnalysisError> {
    let (inactive_file, declarations) = match kind {
        QueryKind::Children => (None, analysis.scoped_children(target, path)?),
        QueryKind::Inactive => {
            let module = analysis.scoped_inactive(target, path)?;
            let file = module.declaration.definition;
            (file.and_then(|file| path_of(&file.uri)), module.children)
        }
    };
    let files: BTreeSet<_> = declarations
        .iter()
        .flat_map(|module| std::iter::once(&module.declaration).chain(module.definition.as_ref()))
        .filter_map(|location| path_of(&location.uri))
        .collect();
    let digests = analysis.digests(files.into_iter().collect())?;
    Ok(Answer {
        inactive_file,
        declarations,
        digests,
    })
}
