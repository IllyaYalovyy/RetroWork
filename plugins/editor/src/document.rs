//! Source documents: their text and editing session, and the one worker that
//! reads, watches and saves their files off the UI thread.

use crate::{
    DOCUMENT_SOURCE, MAX_SOURCE_BYTES, MAX_VIEW_BYTES, SaveFormatters, SourceLanguage,
    SourceLanguages, commands,
    file_config::{FileConfig, is_config_file},
    history::History,
    settings::{FileRules, RulesOf},
    watch::{Pending, Watch, Watches},
};
use retrowork_platform::{
    CommandContext, CommandError, DesktopRequest, DocumentFactory, DocumentId, Inbox, InputAction,
    ModuleResource, NativeValue, OpenedDocument, Question, ResourceChange, Reveal, Shell,
    SourceModel, TextPoint, Tone, ViewContent, ViewEvent, ViewProvider,
    document_file::{self, Destination, Disk, DocumentFile, FileError, FileIdentity, FileView},
    document_session::{
        DocumentSession, ExternalChange, Observed, RecoveryOutcome, SaveTask, SourceEvent, Unsaved,
    },
    recovery::RecoveredText,
    size,
};
use ropey::Rope;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    rc::{Rc, Weak as RcWeak},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

/// Shown for files that cannot be written.
const READ_ONLY: &str = "Read-only file";

/// Shown until the first read of the file finishes.
const LOADING: &str = "Loading source…";
/// The button of a file that is not shown for reading it once more.
const TRY_AGAIN: &str = "try-again";
/// The button that opens such a file in another program.
const OPEN_OUTSIDE: &str = "open-outside";

/// What was read of a file.
#[derive(Debug)]
enum Opened {
    /// A text that can be edited if the system allows it.
    File(DocumentFile),
    /// One that is only shown.
    View(FileView),
}

impl Opened {
    fn path(&self) -> &Path {
        match self {
            Self::File(file) => file.path(),
            Self::View(view) => &view.path,
        }
    }

    fn file_identity(&self) -> Option<FileIdentity> {
        match self {
            Self::File(file) => file.file_identity(),
            Self::View(view) => view.identity,
        }
    }
}

/// Why a file is not shown.
#[derive(Debug)]
struct Refusal {
    reason: String,
    /// Whether another program may show it.
    is_foreign: bool,
}

impl From<String> for Refusal {
    fn from(reason: String) -> Self {
        Self {
            reason,
            is_foreign: false,
        }
    }
}

type Loaded = Result<Opened, Refusal>;
type Delivery = Mutex<Option<Loaded>>;

/// One pending load. A closed document makes its delivery unreachable.
struct Load {
    document: Option<DocumentId>,
    path: PathBuf,
    delivery: Weak<Delivery>,
    inbox: Inbox,
}

/// What one document looked like on disk, and the baseline counter read before looking.
struct Observation {
    path: PathBuf,
    baseline: u64,
    disk: Disk,
}

/// The latest unapplied observation of one document.
type Mailbox = Mutex<Option<Observation>>;

/// Where the worker delivers what it sees when a watched file changes.
#[derive(Clone)]
struct Observer {
    baseline: Arc<AtomicU64>,
    mailbox: Weak<Mailbox>,
    inbox: Inbox,
}

/// Tells every source document to apply its mailbox.
#[derive(Clone, Debug, PartialEq)]
struct DiskObserved;

/// Tells every source document to install a read that has finished, so a new
/// document has its editing session before it is first drawn.
#[derive(Clone, Debug, PartialEq)]
struct ReadFinished;

/// Tells every source document to read its configuration files again, because one
/// of them was saved.
#[derive(Clone, Debug, PartialEq)]
struct ConfigFileSaved;

/// File work shared by all source documents; only the worker performs I/O.
enum Job {
    /// Watched files changed; the worker rereads them before its next job.
    Changed,
    /// A document was opened; its first load waits in the [`Loads`] list.
    Opened,
    Load(Load),
    Prepare {
        document: DocumentId,
        path: PathBuf,
        inbox: Inbox,
    },
    CheckAliases {
        check: AliasCheck,
        inbox: Inbox,
    },
    PrepareCreate {
        path: PathBuf,
        inbox: Inbox,
    },
    Create {
        destination: PathBuf,
        lease: Arc<()>,
        inbox: Inbox,
    },
    Move(Box<Move>),
    Save {
        task: Box<SaveTask>,
        path: PathBuf,
        aliases: Vec<PathBuf>,
        change: Option<ResourceChange>,
        inbox: Inbox,
    },
}

/// A move of a file or folder, which holds its paths until the UI has installed
/// the new baselines of the open documents.
struct Move {
    source: PathBuf,
    destination: PathBuf,
    /// The open documents among what moves.
    documents: Vec<(DocumentId, ResourceChange)>,
    /// Their saved baselines.
    baselines: Vec<DocumentFile>,
    lease: Arc<()>,
    inbox: Inbox,
}

impl Move {
    fn run(self) {
        let Self {
            source,
            destination,
            documents,
            baselines,
            lease,
            inbox,
        } = self;
        let result = DocumentFile::rename(&source, &destination, baselines);
        let _ = inbox.post_blocking(Box::new(move |cx| {
            for (index, (id, change)) in documents.into_iter().enumerate() {
                if let Ok(files) = &result {
                    cx.shell
                        .document(id)
                        .and_then(|tab| tab.provider.session())
                        .expect("reserved document keeps its session")
                        .renamed(files[index].clone());
                }
                cx.shell.finish_resource_change(change, result.is_ok());
            }
            drop(lease);
            let renamed = source.parent() == destination.parent();
            match result {
                Ok(_) => {
                    (cx.shell).files_moved(vec![(source.clone(), destination.clone())]);
                    cx.shell
                        .trace_mut()
                        .record("file.renamed", destination.display().to_string());
                    let name = |path: Option<&OsStr>| {
                        path.unwrap_or_default().to_string_lossy().into_owned()
                    };
                    let (was, is) = (name(source.file_name()), name(destination.file_name()));
                    cx.shell.set_status(if renamed {
                        format!("Renamed {was} to {is}")
                    } else {
                        let folder = destination.parent().and_then(Path::file_name);
                        format!("Moved {is} into {}", name(folder))
                    });
                }
                Err(error) => {
                    let action = if renamed { "rename" } else { "move" };
                    report_file_error(cx, action, &source, &error);
                }
            }
        }));
    }
}

fn report_file_error(
    cx: &mut CommandContext<'_>,
    action: &str,
    path: &Path,
    error: &dyn std::fmt::Display,
) {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let message = format!("Cannot {action} {name}: {error}");
    cx.shell.set_status(&message);
    cx.shell
        .output()
        .append(format!("{message} ({})", path.display()), Tone::Error);
}

/// Checks document ownership and keeps the path reserved through publication.
fn publish_new_file(destination: PathBuf, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let factory = cx
        .services
        .get::<SourceFactory>()
        .ok_or_else(|| CommandError::failed("Source worker is closed"))?;
    let sender = factory.sender.borrow();
    let sender = sender
        .as_ref()
        .ok_or_else(|| CommandError::failed("Source worker is closed"))?;
    if destination.to_str().is_none() {
        return Err(CommandError::failed(
            "Resolved destination path is not UTF-8",
        ));
    }
    if cx.shell.is_read_only_source(&destination) {
        return Err(CommandError::failed("Dependency source is read-only"));
    }
    if cx.shell.file_path_in_use(&destination) {
        return Err(CommandError::failed("Destination is already in use"));
    }
    let lease = cx
        .shell
        .reserve_edit(vec![(destination.clone(), None)])
        .ok_or_else(|| CommandError::failed("A workspace edit is in progress"))?;
    sender
        .try_send(Job::Create {
            destination,
            lease,
            inbox: cx.services.inbox(),
        })
        .map_err(|_| CommandError::failed("Source worker is busy; retry New File"))
}

/// Moves a file or folder on the editor worker to a path where nothing is yet.
/// Open documents among it keep their text and history. Reserves the paths until
/// that is done.
pub fn move_source(
    source: &Path,
    destination: &Path,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    for path in [source, destination] {
        if (cx.shell).is_read_only_source(&document_file::identity(path)) {
            return Err(CommandError::failed("Dependency source is read-only"));
        }
    }
    if destination == source {
        return Ok(());
    }
    if destination.starts_with(source) {
        return Err(CommandError::failed("A folder cannot go into itself"));
    }
    let factory = cx
        .services
        .get::<SourceFactory>()
        .ok_or_else(|| CommandError::failed("Source worker is closed"))?;
    let sender = factory.sender.borrow();
    let sender = sender
        .as_ref()
        .ok_or_else(|| CommandError::failed("Source worker is closed"))?;
    let mut open = Vec::new();
    for tab in cx.shell.documents() {
        let Some(path) = (tab.backing_file())
            .and_then(|file| document_file::moved_path(file, source, destination))
        else {
            continue;
        };
        if let Err(retrowork_platform::CloseError::Blocked(reason)) = tab.provider.can_close() {
            return Err(CommandError::failed(reason));
        }
        let session = (tab.provider.session()).ok_or_else(|| {
            CommandError::failed(format!("{} is read-only or still loading", tab.title))
        })?;
        let baseline = session.rename_baseline().map_err(CommandError::failed)?;
        open.push((tab.id, baseline, path));
    }
    let mut held: Vec<_> = (open.iter())
        .map(|(_, file, _)| (file.path().to_owned(), file.file_identity()))
        .collect();
    held.push((source.to_owned(), None));
    if (held.iter()).any(|(path, identity)| cx.shell.file_reserved(path, *identity)) {
        return Err(CommandError::failed("The source is busy; try again"));
    }
    if cx.shell.file_path_in_use(destination) {
        return Err(CommandError::failed("Destination is already in use"));
    }
    held.push((destination.to_owned(), None));
    let mut changes = Vec::new();
    let admitted = (|| {
        let mut baselines = Vec::new();
        for (id, baseline, path) in open {
            let resource = path.to_str().ok_or("Destination path is not UTF-8")?;
            let title = (path.file_name().unwrap_or_default()).to_string_lossy();
            let change =
                (cx.shell).reserve_resource(id, resource.to_owned(), title.into_owned(), None)?;
            changes.push((id, change));
            baselines.push(baseline);
        }
        let lease = (cx.shell.reserve_edit(held)).ok_or("A workspace edit is in progress")?;
        sender
            .try_send(Job::Move(Box::new(Move {
                source: source.to_owned(),
                destination: destination.to_owned(),
                documents: changes.clone(),
                baselines,
                lease,
                inbox: cx.services.inbox(),
            })))
            .map_err(|_| "The source worker is busy; try again".to_owned())
    })();
    if admitted.is_err() {
        for (_, change) in changes {
            cx.shell.finish_resource_change(change, false);
        }
    }
    admitted.map_err(CommandError::failed)
}

/// Reloads the owning document after the platform has checked discard consent.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reload(pub(crate) DocumentId);

/// The paths still owned by other tabs must match this snapshot when the check returns.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AliasCheck {
    document: DocumentId,
    destination: Destination,
    confirmed: bool,
    paths: Vec<(DocumentId, PathBuf)>,
}

/// Destination selection and worker normalization, addressed to a stable document.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PathEvent {
    Selected {
        document: DocumentId,
        path: PathBuf,
    },
    Prepared {
        document: DocumentId,
        /// The failure names the destination and why it cannot be written.
        result: Result<Destination, String>,
    },
    /// The user agreed to replace the existing file.
    Confirmed {
        document: DocumentId,
        destination: Destination,
    },
    AliasesChecked {
        check: AliasCheck,
        in_use: bool,
    },
}

/// Routes an asynchronous path result only to the document that requested it.
fn deliver_path(document: DocumentId, event: PathEvent, cx: &mut CommandContext<'_>) {
    let Some(provider) = cx.shell.document(document).map(|doc| doc.provider.clone()) else {
        return;
    };
    if let Err(error) = provider.handle(ViewEvent::Native(NativeValue::new(event)), cx) {
        cx.shell.set_status(error.to_string());
        cx.shell.output().append(error.to_string(), Tone::Error);
    }
}

/// Refuses Save, Save As or Reload while an edit owns the backing file.
fn check_workspace_reservation(
    session: &DocumentSession,
    shell: &Shell,
) -> Result<(), CommandError> {
    if let Some(path) = session.backing_path()
        && shell.edit_file_reserved(&path, session.file_identity())
    {
        Err(CommandError::failed("A workspace edit is in progress"))
    } else {
        Ok(())
    }
}

/// The report of a destination that Save As cannot write.
fn cannot_save_as(path: &Path, reason: &dyn std::fmt::Display) -> String {
    format!("Cannot save as {}: {reason}", path.display())
}

fn open_destination(path: &Path) -> CommandError {
    CommandError::failed(cannot_save_as(path, &"it is open in another document"))
}

/// Refuses a destination that another document uses.
fn check_not_open(
    shell: &Shell,
    document: DocumentId,
    destination: &Destination,
) -> Result<(), CommandError> {
    let path = destination.path();
    if shell.is_read_only_source(path) {
        return Err(CommandError::failed("Dependency source is read-only"));
    }
    if shell.file_in_use(document, path, destination.file_identity()) {
        return Err(open_destination(path));
    }
    Ok(())
}

/// What is asked before an existing file is replaced.
fn replace_question(path: &Path) -> Question {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Question {
        kind: "overwrite",
        title: format!("Replace {name}?"),
        detail: format!(
            "{} already exists. Replacing it overwrites its contents. Cancel to keep it unchanged.",
            path.display()
        ),
        agree: "Replace",
        enter: retrowork_platform::Answer::Cancel,
    }
}

/// How many jobs the worker's queue holds, and how many first loads an
/// ordinary open may leave waiting.
const QUEUE_CAPACITY: usize = 16;

/// First loads of opened documents, in the order they were opened. The worker
/// takes one only when its bounded queue is empty, so a save, a new path or a
/// reload waits at most for the read in progress. Ordinary opens leave at most
/// [`QUEUE_CAPACITY`] loads waiting and are refused as busy beyond that;
/// documents reopened from the last session may exceed it, bounded by the
/// saved session. Loads of closed documents are dropped when a load is added.
type Loads = Arc<Mutex<VecDeque<Load>>>;

/// Adds `load` to the waiting first loads after dropping those of closed
/// documents. With a `limit`, refuses it when that many already wait.
fn admit(
    loads: &Mutex<VecDeque<Load>>,
    load: Load,
    limit: Option<usize>,
) -> Result<(), CommandError> {
    let mut loads = loads.lock().unwrap();
    loads.retain(|waiting| waiting.delivery.strong_count() > 0);
    if limit.is_some_and(|limit| loads.len() >= limit) {
        return Err(CommandError::failed(
            "source loader is busy or unavailable; try again",
        ));
    }
    loads.push_back(load);
    Ok(())
}

/// The worker's next job: one already in the bounded queue, then the oldest
/// waiting first load, otherwise the next job to arrive within `wait`.
fn take_job(
    receiver: &mpsc::Receiver<Job>,
    loads: &Mutex<VecDeque<Load>>,
    wait: Option<Duration>,
) -> Result<Job, mpsc::RecvTimeoutError> {
    match receiver.try_recv() {
        Ok(job) => return Ok(job),
        Err(mpsc::TryRecvError::Disconnected) => {
            return Err(mpsc::RecvTimeoutError::Disconnected);
        }
        Err(mpsc::TryRecvError::Empty) => {}
    }
    if let Some(load) = loads.lock().unwrap().pop_front() {
        return Ok(Job::Load(load));
    }
    match wait {
        Some(wait) => receiver.recv_timeout(wait),
        None => (receiver.recv()).map_err(|_| mpsc::RecvTimeoutError::Disconnected),
    }
}

/// Serializes reads and saves through a bounded queue without blocking the UI.
pub(crate) struct SourceFactory {
    rules_of: RulesOf,
    history: Rc<History>,
    languages: Rc<SourceLanguages>,
    sender: RefCell<Option<Arc<mpsc::SyncSender<Job>>>>,
    loads: Loads,
    watches: RefCell<Option<Rc<Watches<Observer>>>>,
    watch_error: Option<String>,
    watch_error_reported: Cell<bool>,
    cancelled: Arc<AtomicBool>,
}

/// Rereads each changed file into its document's mailbox. Returns the inbox to
/// notify when at least one document received an observation. All source documents
/// of a factory share one inbox, so a single notification serves the whole batch.
fn read_changes(pending: &Pending<Observer>, cancelled: &AtomicBool) -> Option<Inbox> {
    let mut delivered = None;
    for (path, observer) in pending.take() {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let baseline = observer.baseline.load(Ordering::Acquire);
        let disk = Disk::read(&path, MAX_SOURCE_BYTES);
        if let Some(mailbox) = observer.mailbox.upgrade() {
            *mailbox.lock().unwrap() = Some(Observation {
                path,
                baseline,
                disk,
            });
            delivered = Some(observer.inbox);
        }
    }
    delivered
}

/// Rereads changed files, then calls `notify` once for the whole batch.
fn report_changes(
    pending: &Pending<Observer>,
    cancelled: &AtomicBool,
    notify: impl FnOnce(&Inbox),
) {
    if let Some(inbox) = read_changes(pending, cancelled) {
        notify(&inbox);
    }
}

/// Asks the UI to let every source document apply the observation in its mailbox.
fn notify_sources(inbox: &Inbox) {
    let _ = inbox.post_blocking(Box::new(|cx| broadcast(DiskObserved, cx)));
}

/// Sends `event` to every open source document.
fn broadcast<T: Clone + std::fmt::Debug + PartialEq + 'static>(
    event: T,
    cx: &mut CommandContext<'_>,
) {
    let sources: Vec<_> = cx
        .shell
        .documents()
        .iter()
        .filter(|document| document.kind.as_str() == DOCUMENT_SOURCE)
        .map(|document| document.provider.clone())
        .collect();
    for provider in sources {
        let _ = provider.handle(ViewEvent::Native(NativeValue::new(event.clone())), cx);
    }
}

impl SourceFactory {
    /// Queues an exclusive empty-file creation, then opens it through the editor.
    pub(crate) fn create(
        &self,
        path: PathBuf,
        cx: &CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.sender
            .borrow()
            .as_ref()
            .ok_or_else(|| CommandError::failed("Source worker is closed"))?
            .try_send(Job::PrepareCreate {
                path,
                inbox: cx.services.inbox(),
            })
            .map_err(|_| CommandError::failed("Source worker is busy; retry New File"))
    }

    pub(crate) fn new(
        rules_of: RulesOf,
        history: Rc<History>,
        languages: Rc<SourceLanguages>,
    ) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
        let sender = Arc::new(sender);
        let wake_sender = Arc::downgrade(&sender);
        let watches = Watches::new(Arc::new(move || {
            if let Some(sender) = wake_sender.upgrade() {
                // A full queue means the worker will check for changes after its current job.
                let _ = sender.try_send(Job::Changed);
            }
        }));
        let (watches, watch_error) = match watches {
            Ok(watches) => (Some(watches), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let pending = watches.as_ref().map(|watches| watches.pending());
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let loads = Loads::default();
        let worker_loads = Arc::clone(&loads);
        std::thread::Builder::new()
            .name("source-files".into())
            .spawn(move || {
                loop {
                    if let Some(pending) = &pending {
                        report_changes(pending, &worker_cancelled, notify_sources);
                    }
                    let wait = pending.as_ref().and_then(Pending::wait);
                    let job = match take_job(&receiver, &worker_loads, wait) {
                        Ok(job) => job,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    if worker_cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let load = match job {
                        Job::Changed | Job::Opened => continue,
                        Job::Load(load) => load,
                        Job::Prepare {
                            document,
                            path,
                            inbox,
                        } => {
                            let result = Destination::inspect(&path)
                                .map_err(|error| cannot_save_as(&path, &error));
                            let _ = inbox.post_blocking(Box::new(move |cx| {
                                deliver_path(document, PathEvent::Prepared { document, result }, cx)
                            }));
                            continue;
                        }
                        Job::CheckAliases { check, inbox } => {
                            let identity = check.destination.file_identity();
                            let in_use = identity.is_some()
                                && check.paths.iter().any(|(_, path)| {
                                    FileIdentity::at(&document_file::identity(path)) == identity
                                });
                            let _ = inbox.post_blocking(Box::new(move |cx| {
                                deliver_path(
                                    check.document,
                                    PathEvent::AliasesChecked { check, in_use },
                                    cx,
                                )
                            }));
                            continue;
                        }
                        Job::PrepareCreate { path, inbox } => {
                            let result = DocumentFile::new_path(&path);
                            let _ = inbox.post_blocking(Box::new(move |cx| match result {
                                Ok(destination) => {
                                    if let Err(error) = publish_new_file(destination, cx) {
                                        report_file_error(cx, "create", &path, &error);
                                    }
                                }
                                Err(error) => report_file_error(cx, "create", &path, &error),
                            }));
                            continue;
                        }
                        Job::Create {
                            destination,
                            lease,
                            inbox,
                        } => {
                            let result = DocumentFile::create_empty(&destination);
                            let _ = inbox.post_blocking(Box::new(move |cx| {
                                drop(lease);
                                if let Err(error) = result {
                                    report_file_error(cx, "create", &destination, &error);
                                } else {
                                    cx.shell
                                        .trace_mut()
                                        .record("file.created", destination.display().to_string());
                                    crate::open_source_file(cx.shell, &destination);
                                }
                            }));
                            continue;
                        }
                        Job::Move(moving) => {
                            moving.run();
                            continue;
                        }
                        Job::Save {
                            task,
                            path,
                            mut aliases,
                            change,
                            inbox,
                        } => {
                            let completed = (*task).run();
                            let succeeded = completed.succeeded();
                            aliases.retain(|alias| {
                                succeeded && alias.canonicalize().as_ref().ok() == Some(&path)
                            });
                            let _ = inbox.post_blocking(Box::new(move |cx| {
                                if let Some(error) = completed.error() {
                                    let message =
                                        format!("Cannot save {}: {error}", path.display());
                                    cx.shell.set_status(&message);
                                    cx.shell.output().append(message, Tone::Error);
                                }
                                if succeeded && is_config_file(&path) {
                                    broadcast(ConfigFileSaved, cx);
                                }
                                if let Some(change) = change {
                                    cx.shell.finish_resource_change(change, succeeded);
                                }
                                drop(completed);
                                cx.shell
                                    .document_save_finished_with_aliases(path, aliases, succeeded);
                            }));
                            continue;
                        }
                    };
                    if load.delivery.strong_count() == 0 {
                        continue;
                    }
                    let result = read_file(&load.path);
                    if worker_cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    if let Some(delivery) = load.delivery.upgrade() {
                        *delivery.lock().unwrap() = Some(result);
                        drop(delivery);
                        let _ = load.inbox.post_blocking(Box::new(move |cx| {
                            let Some(id) = load.document else {
                                broadcast(ReadFinished, cx);
                                return;
                            };
                            if let Some(document) = cx.shell.document(id) {
                                let provider = document.provider.clone();
                                let _ = provider
                                    .handle(ViewEvent::Native(NativeValue::new(ReadFinished)), cx);
                            }
                            if let Some(document) = cx.shell.document(id)
                                && let ViewContent::Source(model) =
                                    document.provider.content(cx.shell)
                            {
                                let message = if model.message.is_empty() {
                                    format!("Reloaded {}", document.resource)
                                } else {
                                    model.message
                                };
                                cx.shell.set_status(message);
                            }
                        }));
                    }
                }
            })?;
        Ok(Self {
            rules_of,
            history,
            languages,
            sender: RefCell::new(Some(sender)),
            loads,
            watches: RefCell::new(watches),
            watch_error,
            watch_error_reported: Cell::new(false),
            cancelled,
        })
    }
}
impl ModuleResource for SourceFactory {
    fn shutdown(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.sender.borrow_mut().take();
        self.watches.borrow_mut().take();
    }
}
impl Drop for SourceFactory {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl SourceFactory {
    /// Creates a source document and leaves its first load waiting for the
    /// worker, refused as busy when `limit` loads already wait.
    fn open_source(
        &self,
        resource: &str,
        limit: Option<usize>,
        identity: Option<FileIdentity>,
        cx: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let path = PathBuf::from(resource);
        if let Some(error) = &self.watch_error
            && !self.watch_error_reported.replace(true)
        {
            cx.shell.output().append(
                format!("Changes made outside RetroWork will not be detected: {error}"),
                Tone::Warning,
            );
        }
        let document = SourceDocument::new(
            Rc::clone(&self.rules_of),
            Rc::clone(&self.history),
            Rc::clone(&self.languages),
            self.sender
                .borrow()
                .as_ref()
                .map(Arc::downgrade)
                .unwrap_or_default(),
            Monitor::new(
                self.watches.borrow().as_ref().map(Rc::downgrade),
                cx.services.inbox(),
            ),
        );
        document.file_identity.set(identity);
        let closed = || CommandError::failed("source loader is closed");
        let sender = self.sender.borrow().clone().ok_or_else(closed)?;
        let load = Load {
            document: None,
            path: path.clone(),
            delivery: Arc::downgrade(&document.delivery),
            inbox: cx.services.inbox(),
        };
        admit(&self.loads, load, limit)?;
        // A full queue means the worker is busy; it takes the load after its current job.
        if let Err(mpsc::TrySendError::Disconnected(_)) = sender.try_send(Job::Opened) {
            return Err(closed());
        }
        Ok(OpenedDocument {
            title: path.file_name().map_or_else(
                || resource.to_owned(),
                |name| name.to_string_lossy().into_owned(),
            ),
            provider: Rc::new(document),
        })
    }
}
impl DocumentFactory for SourceFactory {
    fn identify(&self, resource: &str) -> Result<String, CommandError> {
        let path = document_file::identity(Path::new(resource));
        path.to_str().map(str::to_owned).ok_or_else(|| {
            CommandError::failed(format!(
                "cannot open {resource}: its resolved path is not valid UTF-8, so it has no document key"
            ))
        })
    }

    fn open_path(&self, resource: &str) -> Option<PathBuf> {
        let path = Path::new(resource);
        if path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        {
            // Resolve the directory as the filesystem sees it and keep the final link.
            return Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?));
        }
        Some(path.to_owned())
    }

    fn backing_file(&self, resource: &str) -> Option<PathBuf> {
        Some(PathBuf::from(resource))
    }

    fn open(
        &self,
        resource: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        self.open_source(
            resource,
            Some(QUEUE_CAPACITY),
            FileIdentity::at(Path::new(resource)),
            cx,
        )
    }

    fn open_resolved(
        &self,
        resource: &str,
        _backing_file: Option<&Path>,
        identity: Option<FileIdentity>,
        restoring: bool,
        cx: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        self.open_source(
            resource,
            (!restoring).then_some(QUEUE_CAPACITY),
            identity,
            cx,
        )
    }

    fn check_restore(&self, resource: &str) -> Result<(), String> {
        check_file(resource)
    }
}

/// Refuses a file that no longer exists, is not a regular file, or cannot be
/// opened for reading. Reads metadata and opens the file, but reads none of
/// its contents.
pub(crate) fn check_file(resource: &str) -> Result<(), String> {
    let metadata = fs::metadata(resource).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => "the file no longer exists".to_owned(),
        _ => format!("the file cannot be read: {error}"),
    })?;
    if !metadata.is_file() {
        return Err("it is not a regular file".to_owned());
    }
    fs::File::open(resource)
        .map(drop)
        .map_err(|error| format!("the file cannot be read: {error}"))
}

/// Loads the file admitted at `path`, which must already be its resolved path.
///
/// Fails if the path now resolves elsewhere, such as after it was replaced by a
/// symlink while the load was queued, so the document never edits a file other
/// than the one it is keyed by.
fn read_file(path: &Path) -> Loaded {
    let opened = match DocumentFile::open(path, MAX_SOURCE_BYTES) {
        Err(FileError::TooLarge(_) | FileError::InvalidUtf8) => {
            FileView::read(path, MAX_VIEW_BYTES).map(Opened::View)
        }
        file => file.map(Opened::File),
    };
    let opened = opened.map_err(|error| Refusal {
        reason: format!("Cannot open {}: {error}", path.display()),
        is_foreign: matches!(error, FileError::TooLarge(_) | FileError::NotText),
    })?;
    if opened.path() != path {
        let found = opened.path().display();
        let reason = format!("Cannot open {}: it now resolves to {found}", path.display());
        return Err(reason.into());
    }
    Ok(opened)
}

/// Why the file of `view` is only shown.
fn why_shown(view: &FileView) -> String {
    match view.encoding {
        Some(encoding) => format!("its text is {encoding}"),
        None => format!("it is larger than {}", size(MAX_SOURCE_BYTES)),
    }
}

/// Keeps a document's file watched and holds the observation waiting to be applied.
struct Monitor {
    watches: Option<RcWeak<Watches<Observer>>>,
    inbox: Inbox,
    mailbox: Arc<Mailbox>,
    path: RefCell<Option<PathBuf>>,
    watch: RefCell<Option<Watch<Observer>>>,
    deferred: Cell<bool>,
}
impl Monitor {
    fn new(watches: Option<RcWeak<Watches<Observer>>>, inbox: Inbox) -> Self {
        Self {
            watches,
            inbox,
            mailbox: Arc::new(Mutex::new(None)),
            path: RefCell::new(None),
            watch: RefCell::new(None),
            deferred: Cell::new(false),
        }
    }

    /// Watches `path` instead of the previous file, if it differs. A failure is
    /// reported once for that path and the document goes unwatched.
    fn follow(&self, path: &Path, baseline: Arc<AtomicU64>, shell: &Shell) {
        if self.path.borrow().as_deref() == Some(path) {
            self.recheck_on_resume(path, shell);
            return;
        }
        *self.path.borrow_mut() = Some(path.to_owned());
        self.watch.borrow_mut().take();
        let Some(watches) = self.watches.as_ref().and_then(RcWeak::upgrade) else {
            return;
        };
        let observer = Observer {
            baseline,
            mailbox: Arc::downgrade(&self.mailbox),
            inbox: self.inbox.clone(),
        };
        match watches.watch(path, observer) {
            Ok(watch) => *self.watch.borrow_mut() = Some(watch),
            Err(error) => shell.output().append(
                format!(
                    "Cannot watch {} for changes made outside RetroWork: {error}",
                    path.display()
                ),
                Tone::Warning,
            ),
        }
    }

    fn recheck_on_resume(&self, path: &Path, shell: &Shell) {
        if self.deferred.get() && !shell.edit_file_reserved(path, None) {
            self.deferred.set(false);
            self.recheck();
        }
    }

    /// Takes the newest observation, leaving the mailbox empty.
    fn take(&self) -> Option<Observation> {
        self.mailbox.lock().unwrap().take()
    }

    /// Asks for the file to be observed again.
    fn recheck(&self) {
        if let Some(watch) = self.watch.borrow().as_ref() {
            watch.recheck();
        }
    }
}

/// Holds loaded text and a navigation request that may arrive before the read completes.
struct SourceDocument {
    rules_of: RulesOf,
    languages: Rc<SourceLanguages>,
    /// What the configuration files decided for the file at the path, read
    /// again after a load or when one of those files is saved.
    config: RefCell<Option<(PathBuf, FileConfig)>>,
    pending: Cell<Option<&'static str>>,
    reload_revision: Cell<Option<u64>>,
    delivery: Arc<Delivery>,
    text: RefCell<Arc<str>>,
    hint: RefCell<String>,
    reveal: Cell<Option<Reveal>>,
    /// Remembers where a jump to this document came from.
    history: Rc<History>,
    /// Numbers reveal requests, so a repeated request moves the cursor again.
    serial: Cell<u64>,
    editing: RefCell<Option<DocumentSession>>,
    file_identity: Cell<Option<FileIdentity>>,
    sender: Weak<mpsc::SyncSender<Job>>,
    monitor: Monitor,
    /// The resolved path of the loaded file, for documents that cannot be edited.
    path: RefCell<Option<PathBuf>>,
    /// Whether the file is shown as it was read, although it could not be edited. It
    /// is not followed on disk.
    is_view: Cell<bool>,
    /// Whether the file is not shown, but another program may do so.
    is_foreign: Cell<bool>,
    /// Text from an interrupted session, waiting for the file to load.
    recovered: RefCell<Option<RecoveredText>>,
    /// Where the cursor goes once the text is loaded and a session holds it.
    wanted_cursor: Cell<Option<TextPoint>>,
}
impl SourceDocument {
    fn new(
        rules_of: RulesOf,
        history: Rc<History>,
        languages: Rc<SourceLanguages>,
        sender: Weak<mpsc::SyncSender<Job>>,
        monitor: Monitor,
    ) -> Self {
        Self {
            rules_of,
            history,
            languages,
            config: RefCell::new(None),
            pending: Cell::new(None),
            reload_revision: Cell::new(None),
            delivery: Arc::new(Mutex::new(None)),
            text: RefCell::new(Arc::from("")),
            hint: RefCell::new(LOADING.into()),
            reveal: Cell::new(None),
            serial: Cell::new(0),
            editing: RefCell::new(None),
            file_identity: Cell::new(None),
            sender,
            monitor,
            path: RefCell::new(None),
            is_view: Cell::new(false),
            is_foreign: Cell::new(false),
            recovered: RefCell::new(None),
            wanted_cursor: Cell::new(None),
        }
    }
}
impl SourceDocument {
    /// Installs a finished read: the first load creates the editing session,
    /// a reload replaces its baseline. Does nothing while the read is pending.
    fn apply_delivery(&self, shell: &Shell) -> Option<PathBuf> {
        if let Some(result) = self.delivery.lock().unwrap().take() {
            self.config.take();
            self.pending.set(None);
            if let Some(revision) = self.reload_revision.take() {
                let session = self
                    .editing
                    .borrow()
                    .clone()
                    .expect("reload owns an editing session");
                let result = result.map_err(|refusal| refusal.reason);
                let result = result.and_then(|opened| {
                    let file = match opened {
                        Opened::File(file) => file,
                        Opened::View(view) => {
                            return Err(format!("{}, so it cannot be edited", why_shown(&view)));
                        }
                    };
                    let text = file.text();
                    let changed = session.reload(file, revision)?;
                    *self.text.borrow_mut() = text;
                    self.reveal.set(None);
                    Ok(changed)
                });
                match result {
                    Ok(changed) => {
                        self.hint.borrow_mut().clear();
                        return changed.then(|| session.path());
                    }
                    Err(error) => {
                        let message =
                            format!("Cannot reload {}: {error}", session.path().display());
                        shell.output().append(&message, Tone::Error);
                        *self.hint.borrow_mut() = message;
                    }
                }
            } else {
                let result = result.and_then(|opened| {
                    let path = opened.path();
                    match shell.file_reservation_reason(path, opened.file_identity()) {
                        Some(reason) => {
                            Err(format!("Cannot open {}: {reason}", path.display()).into())
                        }
                        None => Ok(opened),
                    }
                });
                self.is_view.set(matches!(result, Ok(Opened::View(_))));
                self.is_foreign
                    .set(matches!(&result, Err(refusal) if refusal.is_foreign));
                match result {
                    Ok(Opened::View(view)) => {
                        *self.hint.borrow_mut() = format!(
                            "{READ_ONLY}: {}. Reload from Disk shows later changes.",
                            why_shown(&view)
                        );
                        self.file_identity.set(view.identity);
                        *self.text.borrow_mut() = view.text;
                        *self.path.borrow_mut() = Some(view.path);
                    }
                    Ok(Opened::File(file)) => {
                        self.file_identity.set(file.file_identity());
                        *self.text.borrow_mut() = file.text();
                        let dependency = shell.is_read_only_source(file.path());
                        if file.is_read_only() && !dependency {
                            *self.path.borrow_mut() = Some(file.path().to_owned());
                            *self.hint.borrow_mut() = READ_ONLY.into();
                        } else {
                            let session = DocumentSession::new(file);
                            session.set_dependency_read_only(dependency);
                            if let Some(cursor) = self.wanted_cursor.take() {
                                session.set_cursor(cursor);
                            }
                            *self.editing.borrow_mut() = Some(session);
                            *self.hint.borrow_mut() = String::new();
                        }
                    }
                    Err(refusal) => {
                        self.file_identity.set(None);
                        *self.hint.borrow_mut() = refusal.reason;
                    }
                }
            }
        }
        None
    }
}

impl ViewProvider for SourceDocument {
    fn content(&self, shell: &Shell) -> ViewContent {
        if self.reload_revision.get().is_none() {
            self.apply_delivery(shell);
        }
        self.apply_recovery(shell);
        self.watch_file(shell);
        let lines = Arc::clone(&self.text.borrow());
        let analysis = self.analysis_session();
        let path = analysis
            .as_ref()
            .map(DocumentSession::path)
            .or_else(|| self.path.borrow().clone());
        let is_large = lines.len() as u64 > MAX_SOURCE_BYTES;
        let language = (path.as_deref().filter(|_| !is_large))
            .and_then(|path| self.languages.for_file(path, &lines));
        let rules = self.rules(path.as_deref(), language.as_deref(), shell);
        let mut style = rules.style;
        // Counting the rows of a large text would delay the first look at it.
        style.soft_wrap &= !is_large;
        ViewContent::Source(SourceModel {
            language: language.as_ref().map(|language| language.name),
            style,
            text: lines,
            editing: self.session(),
            reveal: self.reveal.get(),
            message: if analysis.is_some_and(|session| session.is_read_only()) {
                READ_ONLY.into()
            } else {
                self.hint.borrow().clone()
            },
            actions: self.remedy().into_iter().collect(),
        })
    }
    fn session(&self) -> Option<DocumentSession> {
        self.analysis_session()
            .filter(|session| !session.is_read_only())
    }
    fn analysis_session(&self) -> Option<DocumentSession> {
        self.editing.borrow().clone()
    }
    fn file_identity(&self) -> Option<FileIdentity> {
        match self.editing.borrow().as_ref() {
            Some(session) => session.file_identity(),
            None => self.file_identity.get(),
        }
    }
    /// Loading until the first read is installed; then loaded, unless that
    /// read failed, whose reason the document shows.
    fn loaded(&self) -> Option<Result<(), String>> {
        if self.editing.borrow().is_some() || self.path.borrow().is_some() {
            return Some(Ok(()));
        }
        let hint = self.hint.borrow();
        (*hint != LOADING).then(|| Err(hint.clone()))
    }
    /// Saves the cursor.
    fn persisted_state(&self) -> Option<Value> {
        let cursor = self.cursor()?;
        Some(json!({ "cursor": { "line": cursor.line, "column": cursor.column } }))
    }
    /// Moves the cursor to the saved place once the text is shown. A value
    /// that is not a cursor is ignored.
    fn restore_state(&self, state: &Value) {
        let number = |key| {
            (state["cursor"][key].as_u64())
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value > 0)
        };
        let (Some(line), Some(column)) = (number("line"), number("column")) else {
            return;
        };
        self.reveal_at(TextPoint::new(line, column));
    }
    fn can_close(&self) -> Result<(), retrowork_platform::CloseError> {
        if let Some(reason) = self.pending.get() {
            return Err(retrowork_platform::CloseError::Blocked(reason.into()));
        }
        self.editing
            .borrow()
            .as_ref()
            .map_or(Ok(()), DocumentSession::can_close)
    }
    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::Reveal(point) = event {
            self.reveal_at(point);
        } else if let ViewEvent::Jump(point) = event {
            self.history.jumped(cx.shell, point, false);
            if let Some(point) = point {
                self.reveal_at(point);
            }
        } else if let ViewEvent::InputAction { action, .. } = event {
            if action == TRY_AGAIN {
                return commands::reload(cx);
            }
            let file = (cx.shell.front_document()).and_then(|document| document.backing_file());
            if let Some(file) = file.map(Path::to_owned) {
                cx.shell.ask_desktop(DesktopRequest::Open(file));
            }
        } else if let ViewEvent::Native(event) = event {
            if let Some(crate::SearchJump(point)) = event.get::<crate::SearchJump>() {
                self.history.jumped(cx.shell, Some(*point), true);
                self.reveal_at(*point);
                return Ok(());
            }
            if let Some(crate::Look(point)) = event.get::<crate::Look>() {
                self.history.looked(cx.shell, *point);
                self.reveal_at(*point);
                return Ok(());
            }
            if event.get::<crate::OpenFile>().is_some() {
                self.history.jumped(cx.shell, None, false);
                self.reveal_at(self.cursor().unwrap_or_default());
                return Ok(());
            }
            if let Some(Reload(document)) = event.get::<Reload>() {
                return self.reload(*document, cx);
            }
            if event.get::<DiskObserved>().is_some() {
                self.apply_observation(cx);
                return Ok(());
            }
            if event.get::<ConfigFileSaved>().is_some() {
                self.config.take();
                return Ok(());
            }
            if event.get::<ReadFinished>().is_some() {
                if let Some(path) = self.apply_delivery(cx.shell) {
                    cx.shell.document_reloaded(path);
                }
                return Ok(());
            }
            if let Some(event) = event.get::<PathEvent>() {
                return self.handle_path(event, cx).inspect_err(|error| {
                    *self.hint.borrow_mut() = error.to_string();
                });
            }
            match event.get::<SourceEvent>() {
                Some(SourceEvent::Edited(text)) => {
                    self.edit_source(|session| session.edit(text.clone()));
                }
                Some(
                    event @ (SourceEvent::Save
                    | SourceEvent::SaveDocument { .. }
                    | SourceEvent::SaveForLaunch { .. }),
                ) => self.save(event, cx)?,
                Some(SourceEvent::Recover(text)) => {
                    *self.recovered.borrow_mut() = Some(text.clone());
                    self.apply_recovery(cx.shell);
                }
                None => {}
            }
        }
        Ok(())
    }

    fn source_edits(
        &self,
        edits: &[retrowork_platform::document_session::SourceEdit],
        _: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.edit_source(|session| session.edit_ranges(edits));
        Ok(())
    }
}

impl SourceDocument {
    fn edit_source(&self, edit: impl FnOnce(&DocumentSession)) {
        if let Some(session) = self.session() {
            edit(&session);
            let status = session.status();
            if status.external.is_some() && !status.dirty {
                // Undo can make it possible to adopt the pending disk change.
                self.monitor.recheck();
            }
        }
    }

    /// Reserves one write, then cleans the ends of the lines and asks for
    /// formatting, except before a launch. If typing continues while that request
    /// is pending, only the original snapshot may be saved.
    fn save(&self, event: &SourceEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let Some(reason) = self.pending.get() {
            return Err(CommandError::failed(reason));
        }
        self.hint.borrow_mut().clear();
        let session = self
            .session()
            .ok_or_else(|| CommandError::failed("Source is read-only or still loading"))?;
        check_workspace_reservation(&session, cx.shell)?;
        let sender = self
            .sender
            .upgrade()
            .ok_or_else(|| CommandError::failed("Source worker is closed"))?;
        let path = session.path();
        let is_launch = matches!(event, SourceEvent::SaveForLaunch { .. });
        let unsaved = session.unsaved().filter(|_| !is_launch);
        let mut task = session.save().map_err(CommandError::failed)?;
        if let Some(edits) = unsaved
            && let Some((text, cursor)) = self.cleaned(&session, &edits, cx.shell)
        {
            (session.replace(edits.revision, text.clone(), Some(cursor)))
                .map_err(CommandError::failed)?;
            task.set_text(text);
        }
        let revision = session.revision();
        let tab = match event {
            SourceEvent::SaveDocument { document, through }
            | SourceEvent::SaveForLaunch { document, through } => {
                task.require_aliases(through.clone());
                cx.shell.document(*document)
            }
            _ => cx.shell.documents().iter().find(|tab| {
                tab.kind.as_str() == DOCUMENT_SOURCE && tab.backing_file() == Some(path.as_path())
            }),
        }
        .filter(|tab| tab.backing_file() == Some(path.as_path()));
        let aliases = tab
            .map(|tab| tab.opened_paths().map(Path::to_owned).collect())
            .unwrap_or_default();
        let formatter = tab.and_then(|tab| {
            if is_launch {
                return None;
            }
            let registry = cx.services.get::<SaveFormatters>()?;
            let formatter = registry
                .values()
                .into_iter()
                .find(|entry| entry.enabled(&path))?;
            Some((tab.id, formatter))
        });
        let inbox = cx.services.inbox();
        let write = move |task| {
            sender
                .try_send(Job::Save {
                    task: Box::new(task),
                    path,
                    aliases,
                    change: None,
                    inbox,
                })
                .map_err(|_| CommandError::failed("Source worker is busy; retry Save"))
        };
        let Some((document, formatter)) = formatter else {
            return write(task);
        };
        cx.shell.set_status("Formatting before saving…");
        let path = session.path();
        formatter.format(
            document,
            Box::new(move |result, cx| {
                let formatted = result.and_then(|edit| {
                    if let Some((text, cursor)) = edit {
                        session.replace(revision, text.clone(), Some(cursor))?;
                        task.set_text(text);
                    }
                    Ok(())
                });
                if let Err(ref reason) = formatted {
                    let name = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    cx.shell
                        .set_status(format!("Saving {name} without formatting: {reason}"));
                    cx.shell.output().append(
                        format!("Saving {} without formatting: {reason}", path.display()),
                        Tone::Warning,
                    );
                }
                if let Err(error) = write(task) {
                    let message = format!("Cannot save {}: {error}", path.display());
                    cx.shell.set_status(&message);
                    cx.shell.output().append(message, Tone::Error);
                    cx.shell.document_save_finished(path, false);
                } else if formatted.is_ok() {
                    cx.shell.set_status(format!("Saving {}…", path.display()));
                }
            }),
            cx,
        );
        Ok(())
    }

    /// The text of `edits` with the ends that its lines are to have in the file, if
    /// it has others, and the place of the caret there.
    fn cleaned(
        &self,
        session: &DocumentSession,
        edits: &Unsaved,
        shell: &Shell,
    ) -> Option<(Rope, TextPoint)> {
        let path = session.path();
        let text = edits.text.to_string();
        let language = self.languages.for_file(&path, &text);
        let rules = self.rules(Some(&path), language.as_deref(), shell);
        let cleaned = (rules.line_ends).clean(&edits.saved.to_string(), &text)?;
        let TextPoint { line, column } = session.cursor();
        let length = cleaned
            .lines()
            .nth(line - 1)
            .map_or(0, |line| line.chars().count());
        let caret = TextPoint::new(line, column.min(length + 1));
        Some((Rope::from(cleaned.as_str()), caret))
    }

    /// Where the cursor is: the editor's, or the restored one until the file
    /// has loaded as an editable document.
    fn cursor(&self) -> Option<TextPoint> {
        (self.editing.borrow().as_ref())
            .map(DocumentSession::cursor)
            .or(self.wanted_cursor.get())
    }

    /// Asks the editor to move the cursor to `point`. The modules see it there
    /// at once, or as soon as the text is loaded.
    fn reveal_at(&self, point: TextPoint) {
        match self.editing.borrow().as_ref() {
            Some(session) => session.set_cursor(point),
            None => self.wanted_cursor.set(Some(point)),
        }
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        self.reveal.set(Some(Reveal { point, serial }));
    }

    /// How the file at `path` is shown and saved. Its configuration files are read
    /// once and their problems written to Output.
    fn rules(
        &self,
        path: Option<&Path>,
        language: Option<&SourceLanguage>,
        shell: &Shell,
    ) -> FileRules {
        let Some(path) = path else {
            return (self.rules_of)(&FileConfig::default());
        };
        let mut cached = self.config.borrow_mut();
        if cached.as_ref().is_none_or(|(known, _)| known != path) {
            let convention = language.and_then(|language| language.indentation);
            let found = FileConfig::read(path).or_convention(convention);
            for problem in &found.problems {
                shell.output().append(problem, Tone::Warning);
            }
            *cached = Some((path.to_owned(), found));
        }
        let (_, found) = cached.as_ref().expect("read above");
        (self.rules_of)(found)
    }

    /// Installs recovered text once the first read has finished, which
    /// reports the outcome to the platform through the session, and writes it
    /// in Output. Text the session rejects, or a document that cannot be
    /// edited, leaves the text stored by the platform for the next start.
    fn apply_recovery(&self, shell: &Shell) {
        if self.recovered.borrow().is_none() {
            return;
        }
        let Some(session) = self.editing.borrow().clone() else {
            if *self.hint.borrow() != LOADING {
                self.recovered.take();
                let reason = match self.path.borrow().as_deref() {
                    Some(path) => format!("{} is read-only", path.display()),
                    None => self.hint.borrow().clone(),
                };
                shell.output().append(
                    format!(
                        "Cannot restore unsaved changes: {reason}. They are kept for the next start."
                    ),
                    Tone::Warning,
                );
            }
            return;
        };
        let recovered = self.recovered.take().expect("checked above");
        let path = session.path();
        let outcome = session.recover(&recovered);
        if matches!(
            outcome,
            Ok(RecoveryOutcome::Restored | RecoveryOutcome::Stale)
        ) {
            // A new text identity makes editors show the recovered session text.
            *self.text.borrow_mut() = Arc::from(recovered.text.to_string());
            self.reveal.set(None);
        }
        let (message, tone) = match outcome {
            Ok(RecoveryOutcome::Restored) => (
                format!("Restored unsaved changes to {}", path.display()),
                Tone::Info,
            ),
            Ok(RecoveryOutcome::Stale) => (
                format!(
                    "Restored unsaved changes to {}, which changed on disk after they were made. Use Save As to keep both versions or Reload to drop the changes.",
                    path.display()
                ),
                Tone::Warning,
            ),
            Ok(RecoveryOutcome::AlreadySaved) => (
                format!("{} already contains the recovered changes", path.display()),
                Tone::Info,
            ),
            Err(error) => (
                format!(
                    "Cannot restore unsaved changes to {}: {error}. They are kept for the next start.",
                    path.display()
                ),
                Tone::Warning,
            ),
        };
        shell.output().append(message, tone);
    }

    /// Keeps watching whichever file the document currently shows.
    fn watch_file(&self, shell: &Shell) {
        if let Some(session) = self.editing.borrow().as_ref() {
            self.monitor
                .follow(&session.path(), session.baseline(), shell);
        } else if let Some(path) = self.path.borrow().as_deref()
            && !self.is_view.get()
        {
            self.monitor.follow(path, Arc::default(), shell);
        }
    }

    /// Applies the newest look at the file: a clean document shows the new contents,
    /// and any difference it cannot absorb is reported in the status and Output.
    fn apply_observation(&self, cx: &mut CommandContext<'_>) {
        let Some(observation) = self.monitor.take() else {
            return;
        };
        if self.pending.get().is_some() {
            // The pending reload or Save As decides the contents; look again afterwards.
            return self.monitor.recheck();
        }
        if cx.shell.edit_file_reserved(&observation.path, None) {
            self.monitor.deferred.set(true);
            return;
        }
        let editing = self.editing.borrow().clone();
        if editing
            .as_ref()
            .is_some_and(|session| session.removed_by_edit() || session.path() != observation.path)
        {
            return;
        }
        let outcome = match editing {
            Some(session) => session.observe(observation.disk, observation.baseline),
            None if self.is_view.get() => return,
            None => self.observe_read_only(observation.disk),
        };
        let path = self.monitor.path.borrow().clone().unwrap_or_default();
        match outcome {
            Observed::Unchanged => {}
            Observed::Resolved => {
                let message = format!("{}: file on disk matches again", path.display());
                cx.shell.output().append(&message, Tone::Info);
                // Replace the conflict warning only if the status bar still shows it.
                if cx
                    .shell
                    .status()
                    .starts_with(&format!("{}: ", path.display()))
                {
                    cx.shell.set_status(message);
                }
            }
            Observed::Stale => self.monitor.recheck(),
            Observed::Refreshed(text) => {
                if self.editing.borrow().is_some() {
                    cx.shell.document_reloaded(observation.path);
                }
                *self.text.borrow_mut() = text;
                self.reveal.set(None);
                // The status bar may hold the answer to the command that
                // changed the file, such as a discard.
                cx.shell.output().append(
                    format!("Reloaded {}: it changed on disk", path.display()),
                    Tone::Info,
                );
            }
            Observed::Flagged(change) => {
                let has_edits = self.session().is_some_and(|it| it.status().dirty);
                if change == ExternalChange::Removed && !has_edits {
                    // A command such as the switch to another branch did it.
                    let message = format!("{} was deleted on disk", path.display());
                    cx.shell.output().append(message, Tone::Info);
                } else {
                    let message = format!("{}: {}", path.display(), change.message(has_edits));
                    cx.shell.set_status(&message);
                    cx.shell.output().append(message, Tone::Warning);
                }
            }
        }
    }

    /// Documents without an editing session show the file as it is and keep no baseline.
    fn observe_read_only(&self, disk: Disk) -> Observed {
        let change = match disk {
            Disk::Present(file) => {
                self.file_identity.set(file.file_identity());
                let before = self.hint.replace(READ_ONLY.into());
                let text = file.text();
                return if *self.text.borrow() != text {
                    Observed::Refreshed(text)
                } else if before != READ_ONLY {
                    Observed::Resolved
                } else {
                    Observed::Unchanged
                };
            }
            Disk::Missing => {
                self.file_identity.set(None);
                ExternalChange::Removed
            }
            Disk::ReadDenied {
                reason, identity, ..
            } => {
                self.file_identity.set(identity);
                ExternalChange::Unreadable(reason)
            }
            Disk::Unreadable(reason, identity) => {
                self.file_identity.set(identity);
                ExternalChange::Unreadable(reason)
            }
        };
        let message = change.message(false);
        if *self.hint.borrow() == message {
            return Observed::Unchanged;
        }
        *self.hint.borrow_mut() = message;
        Observed::Flagged(change)
    }

    /// What may help while the file cannot be shown.
    fn remedy(&self) -> Option<InputAction> {
        let is_refused = matches!(self.loaded(), Some(Err(_)));
        let (id, label) = if self.is_foreign.get() {
            (OPEN_OUTSIDE, "Open in Default Application")
        } else {
            (TRY_AGAIN, "Try Again")
        };
        is_refused.then(|| InputAction {
            id,
            label: label.into(),
            enabled: self.pending.get().is_none(),
        })
    }

    /// Retains the current buffer until a bounded worker read succeeds for this revision.
    fn reload(
        &self,
        document: DocumentId,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if let Some(reason) = self.pending.get() {
            return Err(CommandError::failed(reason));
        }
        let session = self.editing.borrow().clone();
        if let Some(session) = &session {
            check_workspace_reservation(session, cx.shell)?;
            if session.removed_by_edit() {
                return Err(CommandError::failed(
                    "This source was deleted. Use Undo Language Edit or Save As",
                ));
            }
            if session.status().saving {
                return Err(CommandError::failed("A save is still running"));
            }
        }
        let path = match &session {
            Some(session) => session.path(),
            None => (cx.shell.document(document))
                .and_then(|document| document.backing_file())
                .map(Path::to_owned)
                .ok_or_else(|| CommandError::failed("Document is closed"))?,
        };
        self.sender
            .upgrade()
            .ok_or_else(|| CommandError::failed("Source worker is closed"))?
            .try_send(Job::Load(Load {
                document: Some(document),
                path,
                delivery: Arc::downgrade(&self.delivery),
                inbox: cx.services.inbox(),
            }))
            .map_err(|_| CommandError::failed("Source worker is busy; retry Reload"))?;
        self.reload_revision
            .set(session.map(|session| session.revision()));
        self.pending.set(Some("Reloading source"));
        *self.hint.borrow_mut() = "Reloading source…".into();
        Ok(())
    }

    /// Normalizes paths on the worker, then reserves ownership before admitting a write.
    fn handle_path(
        &self,
        event: &PathEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let sender = self
            .sender
            .upgrade()
            .ok_or_else(|| CommandError::failed("Source worker is closed"))?;
        match event {
            PathEvent::Selected { document, path } => {
                if let Some(reason) = self.pending.get() {
                    return Err(CommandError::failed(reason));
                }
                self.pending.set(Some("Preparing Save As"));
                if sender
                    .try_send(Job::Prepare {
                        document: *document,
                        path: path.clone(),
                        inbox: cx.services.inbox(),
                    })
                    .is_err()
                {
                    self.pending.set(None);
                    return Err(CommandError::failed("Source worker is busy; retry Save As"));
                }
                self.hint.borrow_mut().clear();
            }
            PathEvent::Prepared { document, result } => {
                self.pending.set(None);
                let destination = result
                    .as_ref()
                    .map_err(|error| CommandError::failed(error.clone()))?;
                self.validate_as(*document, destination, false, None, cx)?;
            }
            PathEvent::Confirmed {
                document,
                destination,
            } => {
                if let Some(reason) = self.pending.get() {
                    return Err(CommandError::failed(reason));
                }
                self.validate_as(*document, destination, true, None, cx)?;
            }
            PathEvent::AliasesChecked { check, in_use } => {
                self.pending.set(None);
                self.validate_as(
                    check.document,
                    &check.destination,
                    check.confirmed,
                    Some((check, *in_use)),
                    cx,
                )?;
            }
        }
        Ok(())
    }

    /// Validates open backing paths before the prompt and again after consent.
    /// A changed set of tabs invalidates the worker's result.
    fn validate_as(
        &self,
        document: DocumentId,
        destination: &Destination,
        confirmed: bool,
        checked: Option<(&AliasCheck, bool)>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        check_not_open(cx.shell, document, destination)?;
        let path = destination.path();
        if path.to_str().is_none() {
            return Err(CommandError::failed("Destination path is not UTF-8"));
        }
        if destination.file_identity().is_some() {
            let paths: Vec<_> = cx
                .shell
                .documents()
                .iter()
                .filter(|tab| tab.id != document)
                .filter_map(|tab| Some((tab.id, tab.backing_file()?.to_owned())))
                .collect();
            match checked {
                Some((previous, in_use)) if previous.paths == paths => {
                    if in_use {
                        return Err(open_destination(path));
                    }
                }
                _ if !paths.is_empty() => {
                    self.sender
                        .upgrade()
                        .ok_or_else(|| CommandError::failed("Source worker is closed"))?
                        .try_send(Job::CheckAliases {
                            check: AliasCheck {
                                document,
                                destination: destination.clone(),
                                confirmed,
                                paths,
                            },
                            inbox: cx.services.inbox(),
                        })
                        .map_err(|_| {
                            CommandError::failed("Source worker is busy; retry Save As")
                        })?;
                    self.pending.set(Some("Checking Save As destination"));
                    return Ok(());
                }
                _ => {}
            }
        }
        if confirmed || matches!(destination, Destination::New(_)) {
            return self.publish_as(document, destination, cx);
        }
        let event = PathEvent::Confirmed {
            document,
            destination: destination.clone(),
        };
        cx.shell
            .confirm_then(
                document,
                replace_question(path),
                ViewEvent::Native(NativeValue::new(event)),
            )
            .map_err(|error| CommandError::failed(cannot_save_as(path, &error)))?;
        self.hint.borrow_mut().clear();
        Ok(())
    }

    /// Reserves `destination` for `document` and queues the write there. A
    /// refused write leaves the document at its current path.
    fn publish_as(
        &self,
        document: DocumentId,
        destination: &Destination,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let sender = self
            .sender
            .upgrade()
            .ok_or_else(|| CommandError::failed("Source worker is closed"))?;
        let path = destination.path();
        let resource = path
            .to_str()
            .ok_or_else(|| CommandError::failed("Destination path is not UTF-8"))?
            .to_owned();
        let title = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let session = self
            .editing
            .borrow()
            .clone()
            .ok_or_else(|| CommandError::failed("Source is not loaded"))?;
        check_workspace_reservation(&session, cx.shell)?;
        let change = cx
            .shell
            .reserve_resource(document, resource, title, destination.file_identity())
            .map_err(|error| CommandError::failed(cannot_save_as(path, &error)))?;
        let task = match destination {
            Destination::New(path) => session.save_as(path.clone()),
            Destination::Existing(target) => session.overwrite(target.clone()),
        };
        let admitted = task.map_err(CommandError::failed).and_then(|task| {
            sender
                .try_send(Job::Save {
                    task: Box::new(task),
                    path: path.to_owned(),
                    aliases: Vec::new(),
                    change: Some(change.clone()),
                    inbox: cx.services.inbox(),
                })
                .map_err(|_| CommandError::failed("Source worker is busy; retry Save As"))
        });
        if admitted.is_err() {
            cx.shell.finish_resource_change(change, false);
        }
        admitted?;
        self.hint.borrow_mut().clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::line_ends::LineEnds;
    use std::fs;

    /// The rules for documents whose settings are all at their defaults.
    fn default_rules() -> RulesOf {
        Rc::new(|file| FileRules {
            style: retrowork_platform::SourceStyle {
                indentation: file.apply(4, false),
                ..Default::default()
            },
            line_ends: LineEnds::default(),
        })
    }

    fn empty_languages() -> Rc<SourceLanguages> {
        Rc::new(SourceLanguages::new(retrowork_platform::ModuleId::literal(
            crate::MODULE_ID,
        )))
    }

    /// A first load of `path` whose document is alive while `delivery` is.
    fn load(path: &str, delivery: &Arc<Delivery>) -> Load {
        Load {
            document: None,
            path: path.into(),
            delivery: Arc::downgrade(delivery),
            inbox: Inbox::default(),
        }
    }

    #[test]
    fn a_queued_job_is_taken_before_loads_opened_after_it() {
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let loads = Mutex::new(VecDeque::new());
        let alive = Arc::new(Delivery::default());
        let document = serde_json::from_value::<DocumentId>(json!(7)).unwrap();
        sender
            .send(Job::Prepare {
                document,
                path: "/new.rs".into(),
                inbox: Inbox::default(),
            })
            .unwrap();
        for n in 0..3 {
            admit(&loads, load(&format!("/{n}.rs"), &alive), None).unwrap();
        }
        let taken = |job| match job {
            Ok(Job::Prepare { path, .. }) => format!("prepare {}", path.display()),
            Ok(Job::Load(load)) => format!("load {}", load.path.display()),
            Ok(_) => "another job".into(),
            Err(error) => format!("{error:?}"),
        };
        assert_eq!(taken(take_job(&receiver, &loads, None)), "prepare /new.rs");
        for n in 0..3 {
            assert_eq!(
                taken(take_job(&receiver, &loads, None)),
                format!("load /{n}.rs")
            );
        }
        drop(sender);
        assert_eq!(taken(take_job(&receiver, &loads, None)), "Disconnected");
    }

    #[test]
    fn ordinary_opens_are_refused_when_full_and_closed_documents_leave_no_load() {
        let loads = Mutex::new(VecDeque::new());
        let alive = Arc::new(Delivery::default());
        for n in 0..QUEUE_CAPACITY {
            admit(
                &loads,
                load(&format!("/{n}.rs"), &alive),
                Some(QUEUE_CAPACITY),
            )
            .unwrap();
        }
        let refused = admit(&loads, load("/late.rs", &alive), Some(QUEUE_CAPACITY));
        assert!(
            refused.unwrap_err().to_string().contains("busy"),
            "an ordinary open past the limit is refused"
        );
        admit(&loads, load("/restored.rs", &alive), None).unwrap();
        assert_eq!(loads.lock().unwrap().len(), QUEUE_CAPACITY + 1);

        // Documents opened and closed while the worker reads leave nothing.
        drop(alive);
        for n in 0..QUEUE_CAPACITY * 4 {
            let closed = Arc::new(Delivery::default());
            admit(
                &loads,
                load(&format!("/closed-{n}.rs"), &closed),
                Some(QUEUE_CAPACITY),
            )
            .unwrap();
        }
        assert_eq!(loads.lock().unwrap().len(), 1);
    }

    #[test]
    fn load_errors_include_the_path() {
        let path = Path::new("/nonexistent-retrowork-source");
        assert!(
            read_file(path)
                .unwrap_err()
                .reason
                .contains(&*path.to_string_lossy())
        );
    }
    #[cfg(unix)]
    #[test]
    fn a_queued_load_refuses_a_path_that_was_replaced_by_a_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let (admitted, other) = (root.join("a.rs"), root.join("b.rs"));
        fs::write(&admitted, "a").unwrap();
        fs::write(&other, "b").unwrap();
        assert_eq!(read_file(&admitted).unwrap().path(), admitted);

        fs::remove_file(&admitted).unwrap();
        std::os::unix::fs::symlink(&other, &admitted).unwrap();
        let error = read_file(&admitted).unwrap_err().reason;
        assert!(error.contains("now resolves to"), "{error}");

        let document = SourceDocument::new(
            default_rules(),
            Rc::default(),
            empty_languages(),
            Weak::new(),
            Monitor::new(None, Inbox::default()),
        );
        *document.delivery.lock().unwrap() = Some(read_file(&admitted));
        let ViewContent::Source(model) = document.content(&Shell::default()) else {
            panic!("source")
        };
        assert!(model.editing.is_none());
        assert!(model.message.contains("now resolves to"));
        assert!(model.text.is_empty());
        assert_eq!(fs::read_to_string(&other).unwrap(), "b");
    }
    #[test]
    fn a_file_that_cannot_be_watched_is_reported_once() {
        let watches = Watches::new(Arc::new(|| {})).unwrap();
        let monitor = Monitor::new(Some(Rc::downgrade(&watches)), Inbox::default());
        let shell = Shell::default();
        let path = Path::new("/nonexistent-retrowork/source.rs");
        monitor.follow(path, Arc::default(), &shell);
        monitor.follow(path, Arc::default(), &shell);
        monitor.recheck();
        let lines = shell.output().lines();
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0]
                .text
                .contains("Cannot watch /nonexistent-retrowork")
        );
        assert!(monitor.take().is_none());
    }

    #[test]
    fn read_only_documents_report_each_disk_problem_once_and_recover() {
        let document = SourceDocument::new(
            default_rules(),
            Rc::default(),
            empty_languages(),
            Weak::new(),
            Monitor::new(None, Inbox::default()),
        );
        *document.text.borrow_mut() = Arc::from("shown");
        let unreadable = || Disk::Unreadable("too big".into(), None);
        assert!(matches!(
            document.observe_read_only(unreadable()),
            Observed::Flagged(ExternalChange::Unreadable(_))
        ));
        assert_eq!(
            document.observe_read_only(unreadable()),
            Observed::Unchanged
        );
        assert!(document.hint.borrow().contains("too big"));
        assert!(matches!(
            document.observe_read_only(Disk::Missing),
            Observed::Flagged(ExternalChange::Removed)
        ));
    }

    /// Opens source documents that watch their files through shared `Watches`.
    struct WatchedSources {
        watches: Rc<Watches<Observer>>,
        documents: Rc<RefCell<Vec<Rc<SourceDocument>>>>,
    }
    impl DocumentFactory for WatchedSources {
        fn open(
            &self,
            resource: &str,
            cx: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            let monitor = Monitor::new(Some(Rc::downgrade(&self.watches)), cx.services.inbox());
            let document = Rc::new(SourceDocument::new(
                default_rules(),
                Rc::default(),
                empty_languages(),
                Weak::new(),
                monitor,
            ));
            let file = DocumentFile::open(resource, MAX_SOURCE_BYTES)
                .map_err(|error| CommandError::failed(error.to_string()))?;
            *document.text.borrow_mut() = file.text();
            let session = DocumentSession::new(file);
            document
                .monitor
                .follow(&session.path(), session.baseline(), cx.shell);
            *document.editing.borrow_mut() = Some(session);
            self.documents.borrow_mut().push(Rc::clone(&document));
            Ok(OpenedDocument {
                title: resource.into(),
                provider: document,
            })
        }
    }
    struct WatchedSourcesModule(Rc<Watches<Observer>>, Rc<RefCell<Vec<Rc<SourceDocument>>>>);
    impl retrowork_platform::Module for WatchedSourcesModule {
        fn manifest(&self) -> retrowork_platform::ModuleManifest {
            retrowork_platform::ModuleManifest::bundled(
                "test.sources",
                "Sources",
                semver::Version::new(0, 1, 0),
            )
        }
        fn activate(
            &self,
            cx: &mut retrowork_platform::ActivationContext<'_>,
        ) -> Result<(), retrowork_platform::ActivationError> {
            cx.document_factory(
                retrowork_platform::DocumentKind::literal(DOCUMENT_SOURCE),
                Rc::new(WatchedSources {
                    watches: Rc::clone(&self.0),
                    documents: Rc::clone(&self.1),
                }),
            )
        }
    }

    /// Runs the production batch report on a worker thread, as the source worker does.
    fn report_in_worker(pending: &Pending<Observer>, cancelled: &AtomicBool) {
        std::thread::scope(|scope| {
            scope
                .spawn(|| report_changes(pending, cancelled, notify_sources))
                .join()
                .unwrap();
        });
    }

    /// Runs queued completions and returns how many there were.
    fn drain(platform: &mut retrowork_platform::Platform) -> usize {
        let mut completions = 0;
        loop {
            match platform.pump() {
                0 => return completions,
                ran => completions += ran,
            }
        }
    }

    #[test]
    fn a_batch_of_changed_files_queues_one_callback_and_each_document_applies_its_own() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let watches = Watches::new(Arc::new(|| {})).unwrap();
        let documents = Rc::new(RefCell::new(Vec::new()));
        let mut platform = retrowork_platform::Platform::builder()
            .module(WatchedSourcesModule(
                Rc::clone(&watches),
                Rc::clone(&documents),
            ))
            .build();
        let paths: Vec<_> = (0..5)
            .map(|number| root.join(format!("{number}.rs")))
            .collect();
        for path in &paths {
            fs::write(path, "before").unwrap();
            platform.shell_mut().open_document(
                retrowork_platform::DocumentKind::literal(DOCUMENT_SOURCE),
                path.to_str().unwrap(),
            );
            platform.flush_requests().unwrap();
        }
        assert_eq!(documents.borrow().len(), paths.len());
        let pending = watches.pending();
        pending.take();
        for (number, path) in paths.iter().enumerate() {
            fs::write(path, format!("contents {number}")).unwrap();
        }
        for document in documents.borrow().iter() {
            document.monitor.recheck();
        }

        let is_applied = |(number, document): (usize, &Rc<SourceDocument>)| {
            let session = document.editing.borrow().clone().unwrap();
            session.text() == format!("contents {number}")
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !documents.borrow().iter().enumerate().all(is_applied) {
            assert!(
                std::time::Instant::now() < deadline,
                "every document shows its file"
            );
            report_in_worker(&pending, &AtomicBool::new(false));
            assert!(
                drain(&mut platform) <= 1,
                "one callback serves the whole batch"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_empty_or_cancelled_batch_queues_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("a.rs");
        fs::write(&path, "text").unwrap();
        let watches = Watches::new(Arc::new(|| {})).unwrap();
        let pending = watches.pending();
        let mailbox = Arc::new(Mailbox::default());
        let observer = Observer {
            baseline: Arc::default(),
            mailbox: Arc::downgrade(&mailbox),
            inbox: Inbox::default(),
        };
        let watch = watches.watch(&path, observer).unwrap();
        std::thread::sleep(crate::watch::QUIET);
        let notifications = Cell::new(0);
        let count = |_: &Inbox| notifications.set(notifications.get() + 1);
        let cancelled = AtomicBool::new(true);
        report_changes(&pending, &cancelled, count);
        assert!(mailbox.lock().unwrap().is_none());
        report_changes(&pending, &cancelled, count);
        assert_eq!(notifications.get(), 0, "nothing was read or flagged");
        cancelled.store(false, Ordering::Release);
        watch.recheck();
        report_changes(&pending, &cancelled, count);
        assert_eq!(notifications.get(), 1);
        report_changes(&pending, &cancelled, count);
        assert_eq!(notifications.get(), 1, "an empty batch notifies nobody");
    }

    #[test]
    fn closing_a_document_releases_its_buffer_and_pending_delivery() {
        let document = SourceDocument::new(
            default_rules(),
            Rc::default(),
            empty_languages(),
            Weak::new(),
            Monitor::new(None, Inbox::default()),
        );
        let buffer = Arc::downgrade(&document.text.borrow());
        let delivery = Arc::downgrade(&document.delivery);
        drop(document);
        assert!(buffer.upgrade().is_none());
        assert!(delivery.upgrade().is_none());
    }
}
