//! Bounded file work and editing sessions owned by open source documents.

use crate::{
    MAX_SOURCE_BYTES,
    watch::{Pending, Watch, Watches},
};
use retrowork_platform::{
    CommandContext, CommandError, DocumentFactory, DocumentId, Inbox, ModuleResource, NativeValue,
    OpenedDocument, ResourceChange, Shell, SourceModel, Tone, ViewContent, ViewEvent, ViewProvider,
    document_file::{self, Disk, DocumentFile},
    document_session::{
        DocumentSession, ExternalChange, Observed, RecoveryOutcome, SaveTask, SourceEvent,
    },
    recovery::RecoveredText,
};
use std::{
    cell::{Cell, RefCell},
    io,
    path::{Path, PathBuf},
    rc::{Rc, Weak as RcWeak},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

/// How long the worker waits before it tries again to watch a recreated directory.
const RECOVERY_PAUSE: Duration = Duration::from_secs(1);

/// Shown for files that cannot be written.
const READ_ONLY: &str = "Read-only file";

/// Shown until the first read of the file finishes.
const LOADING: &str = "Loading source…";

type Loaded = Result<DocumentFile, String>;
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

/// File work shared by all source documents; only the worker performs I/O.
enum Job {
    /// Watched files changed; the worker rereads them before its next job.
    Changed,
    Load(Load),
    Prepare {
        document: DocumentId,
        path: PathBuf,
        inbox: Inbox,
    },
    Save {
        task: Box<SaveTask>,
        path: PathBuf,
        change: Option<ResourceChange>,
        inbox: Inbox,
    },
}

/// Reloads the owning document after the platform has checked discard consent.
#[derive(Clone, Debug, PartialEq)]
struct Reload(DocumentId);

/// Requests a disk reload without applying discard consent to another tab.
pub(crate) fn reload(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let (document, _) = save_target(cx.shell, cx.args).map_err(CommandError::failed)?;
    cx.shell
        .discard_then(
            document,
            ViewEvent::Native(retrowork_platform::NativeValue::new(Reload(document))),
        )
        .map_err(CommandError::failed)
}

/// Destination selection and worker normalization, addressed to a stable document.
#[derive(Clone, Debug, PartialEq)]
enum PathEvent {
    Selected {
        document: DocumentId,
        path: PathBuf,
    },
    Prepared {
        document: DocumentId,
        result: Result<PathBuf, String>,
    },
}

/// Routes an asynchronous path result only to the document that requested it.
fn deliver_path(document: DocumentId, event: PathEvent, cx: &mut CommandContext<'_>) {
    let Some(provider) = cx.shell.document(document).map(|doc| doc.provider.clone()) else {
        return;
    };
    if let Err(error) = provider.handle(
        ViewEvent::Native(retrowork_platform::NativeValue::new(event)),
        cx,
    ) {
        cx.shell.set_status(error.to_string());
        cx.shell
            .output()
            .append(error.to_string(), retrowork_platform::Tone::Error);
    }
}

/// Validates a source target, including a captured system-picker response.
pub(crate) fn save_target(
    shell: &Shell,
    args: Option<&serde_json::Value>,
) -> Result<(DocumentId, DocumentSession), String> {
    let document = if let Some(id) = args.and_then(|args| args.get("document")) {
        let id = serde_json::from_value(id.clone()).map_err(|_| "Invalid document identity")?;
        shell.document(id)
    } else {
        shell.active_document()
    }
    .ok_or("Document is closed")?;
    if document.kind.as_str() != crate::DOCUMENT_SOURCE {
        return Err("This document is not a source file".into());
    }
    if let Err(retrowork_platform::CloseError::Blocked(reason)) = document.provider.can_close() {
        return Err(reason);
    }
    let ViewContent::Source(model) = document.provider.content(shell) else {
        return Err("Source is not loaded".into());
    };
    let session = model.editing.ok_or_else(|| {
        if model.message.is_empty() {
            "Source is not editable".into()
        } else {
            model.message
        }
    })?;
    Ok((document.id, session))
}

/// Finds dirty sources without an outstanding write, including background tabs.
fn pending_sources(shell: &Shell) -> impl Iterator<Item = &retrowork_platform::Document> {
    shell.documents().iter().filter(|document| {
        if document.kind.as_str() != crate::DOCUMENT_SOURCE {
            return false;
        }
        let ViewContent::Source(model) = document.provider.content(shell) else {
            return false;
        };
        model.editing.is_some_and(|session| {
            let status = session.status();
            status.dirty && !status.saving
        })
    })
}

/// Save All is available even when the active tab is not an editable source.
pub(crate) fn can_save_all(shell: &Shell) -> Result<(), String> {
    pending_sources(shell)
        .next()
        .map(|_| ())
        .ok_or_else(|| "No changes waiting to be saved".into())
}

/// Attempts every pending source independently without changing the active tab.
/// Admission failures are reported individually; accepted writes finish asynchronously.
pub(crate) fn save_all(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let sources: Vec<_> = pending_sources(cx.shell)
        .map(|document| (document.resource.clone(), document.provider.clone()))
        .collect();
    let mut rejected = false;
    for (resource, provider) in sources {
        if let Err(error) = provider.handle(SourceEvent::Save.into(), cx) {
            rejected = true;
            cx.shell.output().append(
                format!("Cannot save {resource}: {error}"),
                retrowork_platform::Tone::Error,
            );
        }
    }
    if rejected {
        return Err(CommandError::failed(
            "Some saves could not start; see Output",
        ));
    }
    Ok(())
}

/// Opens the system Save As picker or handles its response for the original document.
pub(crate) fn save_as(cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
    let (document, session) = save_target(cx.shell, cx.args).map_err(CommandError::failed)?;
    if let Some(path) = cx.args.and_then(|args| args.get("path")) {
        let path = serde_json::from_value(path.clone())
            .map_err(|_| CommandError::failed("Invalid destination path"))?;
        let provider = cx
            .shell
            .document(document)
            .expect("validated document")
            .provider
            .clone();
        provider.handle(
            ViewEvent::Native(retrowork_platform::NativeValue::new(PathEvent::Selected {
                document,
                path,
            })),
            cx,
        )
    } else {
        let path = session.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        cx.shell
            .choose_save_path(retrowork_platform::SavePathRequest {
                document,
                directory: path.parent().unwrap_or(Path::new(".")).to_owned(),
                name,
                command: retrowork_platform::CommandId::literal(crate::COMMAND_SAVE_AS),
            });
        Ok(())
    }
}

/// Serializes reads and saves through a bounded queue without blocking the UI.
pub(crate) struct SourceFactory {
    sender: RefCell<Option<Arc<mpsc::SyncSender<Job>>>>,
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
            *mailbox.lock().unwrap() = Some(Observation { baseline, disk });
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
    let _ = inbox.post_blocking(Box::new(|cx| {
        let sources: Vec<_> = cx
            .shell
            .documents()
            .iter()
            .filter(|document| document.kind.as_str() == crate::DOCUMENT_SOURCE)
            .map(|document| document.provider.clone())
            .collect();
        for provider in sources {
            let _ = provider.handle(ViewEvent::Native(NativeValue::new(DiskObserved)), cx);
        }
    }));
}

/// Waits for the next job. While a directory waits to be watched again the wait
/// is bounded, so the worker can retry.
fn next_job(
    receiver: &mpsc::Receiver<Job>,
    recovering: bool,
) -> Result<Job, mpsc::RecvTimeoutError> {
    if recovering {
        receiver.recv_timeout(RECOVERY_PAUSE)
    } else {
        receiver
            .recv()
            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
    }
}

impl SourceFactory {
    pub(crate) fn new() -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Job>(16);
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
        std::thread::Builder::new()
            .name("source-files".into())
            .spawn(move || {
                loop {
                    if let Some(pending) = &pending {
                        report_changes(pending, &worker_cancelled, notify_sources);
                    }
                    let recovering = pending.as_ref().is_some_and(Pending::is_recovering);
                    let job = match next_job(&receiver, recovering) {
                        Ok(job) => job,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    if worker_cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let load = match job {
                        Job::Changed => continue,
                        Job::Load(load) => load,
                        Job::Prepare {
                            document,
                            path,
                            inbox,
                        } => {
                            let result =
                                DocumentFile::new_path(&path).map_err(|error| error.to_string());
                            let _ = inbox.post_blocking(Box::new(move |cx| {
                                deliver_path(document, PathEvent::Prepared { document, result }, cx)
                            }));
                            continue;
                        }
                        Job::Save {
                            task,
                            path,
                            change,
                            inbox,
                        } => {
                            let completed = (*task).run();
                            let _ = inbox.post_blocking(Box::new(move |cx| {
                                if let Some(error) = completed.error() {
                                    let message =
                                        format!("Cannot save {}: {error}", path.display());
                                    cx.shell.set_status(&message);
                                    cx.shell
                                        .output()
                                        .append(message, retrowork_platform::Tone::Error);
                                }
                                if let Some(change) = change {
                                    cx.shell
                                        .finish_resource_change(change, completed.succeeded());
                                }
                                drop(completed);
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
                            if let Some(document) =
                                load.document.and_then(|id| cx.shell.document(id))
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
            sender: RefCell::new(Some(sender)),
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
impl DocumentFactory for SourceFactory {
    fn identify(&self, resource: &str) -> Result<String, CommandError> {
        let path = document_file::identity(Path::new(resource));
        path.to_str().map(str::to_owned).ok_or_else(|| {
            CommandError::failed(format!(
                "cannot open {resource}: its resolved path is not valid UTF-8, so it has no document key"
            ))
        })
    }

    fn open(
        &self,
        resource: &str,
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
        self.sender
            .borrow()
            .as_ref()
            .ok_or_else(|| CommandError::failed("source loader is closed"))?
            .try_send(Job::Load(Load {
                document: None,
                path: path.clone(),
                delivery: Arc::downgrade(&document.delivery),
                inbox: cx.services.inbox(),
            }))
            .map_err(|_| CommandError::failed("source loader is busy or unavailable; try again"))?;
        Ok(OpenedDocument {
            title: path.file_name().map_or_else(
                || resource.to_owned(),
                |name| name.to_string_lossy().into_owned(),
            ),
            provider: Rc::new(document),
        })
    }
}

/// Loads the file admitted at `path`, which must already be its resolved path.
///
/// Fails if the path now resolves elsewhere, such as after it was replaced by a
/// symlink while the load was queued, so the document never edits a file other
/// than the one it is keyed by.
fn read_file(path: &Path) -> Loaded {
    let file = DocumentFile::open(path, MAX_SOURCE_BYTES)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    if file.path() != path {
        return Err(format!(
            "cannot open {}: it now resolves to {}",
            path.display(),
            file.path().display()
        ));
    }
    Ok(file)
}

/// Keeps a document's file watched and holds the observation waiting to be applied.
struct Monitor {
    watches: Option<RcWeak<Watches<Observer>>>,
    inbox: Inbox,
    mailbox: Arc<Mailbox>,
    path: RefCell<Option<PathBuf>>,
    watch: RefCell<Option<Watch<Observer>>>,
}
impl Monitor {
    fn new(watches: Option<RcWeak<Watches<Observer>>>, inbox: Inbox) -> Self {
        Self {
            watches,
            inbox,
            mailbox: Arc::new(Mutex::new(None)),
            path: RefCell::new(None),
            watch: RefCell::new(None),
        }
    }

    /// Watches `path` instead of the previous file, if it differs. A failure is
    /// reported once for that path and the document goes unwatched.
    fn follow(&self, path: &Path, baseline: Arc<AtomicU64>, shell: &Shell) {
        if self.path.borrow().as_deref() == Some(path) {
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
    pending: Cell<Option<&'static str>>,
    reload_revision: Cell<Option<u64>>,
    delivery: Arc<Delivery>,
    text: RefCell<Arc<str>>,
    hint: RefCell<String>,
    line: Cell<Option<usize>>,
    editing: RefCell<Option<DocumentSession>>,
    sender: Weak<mpsc::SyncSender<Job>>,
    monitor: Monitor,
    /// The resolved path of the loaded file, for documents that cannot be edited.
    path: RefCell<Option<PathBuf>>,
    /// Text from an interrupted session, waiting for the file to load.
    recovered: RefCell<Option<RecoveredText>>,
}
impl SourceDocument {
    fn new(sender: Weak<mpsc::SyncSender<Job>>, monitor: Monitor) -> Self {
        Self {
            pending: Cell::new(None),
            reload_revision: Cell::new(None),
            delivery: Arc::new(Mutex::new(None)),
            text: RefCell::new(Arc::from("")),
            hint: RefCell::new(LOADING.into()),
            line: Cell::new(None),
            editing: RefCell::new(None),
            sender,
            monitor,
            path: RefCell::new(None),
            recovered: RefCell::new(None),
        }
    }
}
impl ViewProvider for SourceDocument {
    fn content(&self, shell: &Shell) -> ViewContent {
        if let Some(result) = self.delivery.lock().unwrap().take() {
            if let Some(revision) = self.reload_revision.take() {
                self.pending.set(None);
                let session = self
                    .editing
                    .borrow()
                    .clone()
                    .expect("reload owns an editing session");
                let result = result.and_then(|file| {
                    let text = file.text();
                    session.reload(file, revision)?;
                    *self.text.borrow_mut() = text;
                    self.line.set(None);
                    Ok(())
                });
                match result {
                    Ok(()) => self.hint.borrow_mut().clear(),
                    Err(error) => {
                        let message =
                            format!("Cannot reload {}: {error}", session.path().display());
                        shell
                            .output()
                            .append(&message, retrowork_platform::Tone::Error);
                        *self.hint.borrow_mut() = message;
                    }
                }
            } else {
                match result {
                    Ok(file) => {
                        *self.text.borrow_mut() = file.text();
                        if file.is_read_only() {
                            *self.path.borrow_mut() = Some(file.path().to_owned());
                            *self.hint.borrow_mut() = READ_ONLY.into();
                        } else {
                            *self.editing.borrow_mut() = Some(DocumentSession::new(file));
                            *self.hint.borrow_mut() = String::new();
                        }
                    }
                    Err(error) => *self.hint.borrow_mut() = error,
                }
            }
        }
        self.apply_recovery(shell);
        self.watch_file(shell);
        let lines = Arc::clone(&self.text.borrow());
        ViewContent::Source(SourceModel {
            text: lines,
            editing: self.editing.borrow().clone(),
            reveal_line: self.line.get(),
            message: self.hint.borrow().clone(),
        })
    }
    fn session(&self) -> Option<DocumentSession> {
        self.editing.borrow().clone()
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
        if let ViewEvent::RevealLine(line) = event {
            self.line.set(Some(line));
        } else if let ViewEvent::Native(event) = event {
            if let Some(Reload(document)) = event.get::<Reload>() {
                return self.reload(*document, cx);
            }
            if event.get::<DiskObserved>().is_some() {
                self.apply_observation(cx);
                return Ok(());
            }
            if let Some(event) = event.get::<PathEvent>() {
                return self.handle_path(event, cx).inspect_err(|error| {
                    *self.hint.borrow_mut() = error.to_string();
                });
            }
            match event.get::<SourceEvent>() {
                Some(SourceEvent::Edited(text)) => {
                    if let Some(session) = self.editing.borrow().as_ref() {
                        session.edit(text.clone());
                        let status = session.status();
                        if status.external.is_some() && !status.dirty {
                            // Undo made the buffer clean, so the disk copy it ignored can now be adopted.
                            self.monitor.recheck();
                        }
                    }
                }
                Some(SourceEvent::Save) => {
                    if let Some(reason) = self.pending.get() {
                        return Err(CommandError::failed(reason));
                    }
                    self.hint.borrow_mut().clear();
                    let editing = self.editing.borrow();
                    let session = editing
                        .as_ref()
                        .ok_or_else(|| CommandError::failed("Source is not loaded"))?;
                    let task = session.save().map_err(CommandError::failed)?;
                    self.sender
                        .upgrade()
                        .ok_or_else(|| CommandError::failed("Source worker is closed"))?
                        .try_send(Job::Save {
                            task: Box::new(task),
                            path: session.path(),
                            change: None,
                            inbox: cx.services.inbox(),
                        })
                        .map_err(|_| CommandError::failed("Source worker is busy; retry Save"))?;
                }
                Some(SourceEvent::Recover(text)) => {
                    *self.recovered.borrow_mut() = Some(text.clone());
                    self.apply_recovery(cx.shell);
                }
                None => {}
            }
        }
        Ok(())
    }
}

impl SourceDocument {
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
            self.line.set(None);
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
        } else if let Some(path) = self.path.borrow().as_deref() {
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
        let editing = self.editing.borrow().clone();
        let outcome = match editing {
            Some(session) => session.observe(observation.disk, observation.baseline),
            None => self.observe_read_only(observation.disk),
        };
        let path = self.monitor.path.borrow().clone().unwrap_or_default();
        let (message, tone) = match outcome {
            Observed::Unchanged => return,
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
                return;
            }
            Observed::Stale => return self.monitor.recheck(),
            Observed::Refreshed(text) => {
                *self.text.borrow_mut() = text;
                self.line.set(None);
                (
                    format!("Reloaded {}: it changed on disk", path.display()),
                    Tone::Info,
                )
            }
            Observed::Flagged(change) => (format!("{}: {change}", path.display()), Tone::Warning),
        };
        cx.shell.set_status(&message);
        cx.shell.output().append(message, tone);
    }

    /// Documents without an editing session show the file as it is and keep no baseline.
    fn observe_read_only(&self, disk: Disk) -> Observed {
        let change = match disk {
            Disk::Present(file) => {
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
            Disk::Missing => ExternalChange::Removed,
            Disk::Unreadable(reason) => ExternalChange::Unreadable(reason),
        };
        let message = change.to_string();
        if *self.hint.borrow() == message {
            return Observed::Unchanged;
        }
        *self.hint.borrow_mut() = message;
        Observed::Flagged(change)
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
        let session = self
            .editing
            .borrow()
            .clone()
            .ok_or_else(|| CommandError::failed("Source is not editable"))?;
        if session.status().saving {
            return Err(CommandError::failed("A save is still running"));
        }
        self.sender
            .upgrade()
            .ok_or_else(|| CommandError::failed("Source worker is closed"))?
            .try_send(Job::Load(Load {
                document: Some(document),
                path: session.path(),
                delivery: Arc::downgrade(&self.delivery),
                inbox: cx.services.inbox(),
            }))
            .map_err(|_| CommandError::failed("Source worker is busy; retry Reload"))?;
        self.reload_revision.set(Some(session.revision()));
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
                let path = result
                    .as_ref()
                    .map_err(|error| CommandError::failed(error.clone()))?;
                for other in cx.shell.documents().iter().filter(|other| {
                    other.id != *document && other.kind.as_str() == crate::DOCUMENT_SOURCE
                }) {
                    if let ViewContent::Source(model) = other.provider.content(cx.shell)
                        && model.editing.is_some_and(|session| session.path() == *path)
                    {
                        return Err(CommandError::failed("Destination is already open"));
                    }
                }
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
                let change = cx
                    .shell
                    .reserve_resource(*document, resource, title)
                    .map_err(CommandError::failed)?;
                let admitted = session
                    .save_as(path.clone())
                    .map_err(CommandError::failed)
                    .and_then(|task| {
                        sender
                            .try_send(Job::Save {
                                task: Box::new(task),
                                path: path.clone(),
                                change: Some(change.clone()),
                                inbox: cx.services.inbox(),
                            })
                            .map_err(|_| {
                                CommandError::failed("Source worker is busy; retry Save As")
                            })
                    });
                if admitted.is_err() {
                    cx.shell.finish_resource_change(change, false);
                }
                admitted?;
                self.hint.borrow_mut().clear();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn load_errors_include_the_path() {
        let path = Path::new("/nonexistent-retrowork-source");
        assert!(
            read_file(path)
                .unwrap_err()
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
        let error = read_file(&admitted).unwrap_err();
        assert!(error.contains("now resolves to"), "{error}");

        let document = SourceDocument::new(Weak::new(), Monitor::new(None, Inbox::default()));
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
    fn a_file_that_cannot_bewatched_is_reported_once() {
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
        let document = SourceDocument::new(Weak::new(), Monitor::new(None, Inbox::default()));
        *document.text.borrow_mut() = Arc::from("shown");
        let unreadable = || Disk::Unreadable("too big".into());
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
            let document = Rc::new(SourceDocument::new(Weak::new(), monitor));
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
                retrowork_platform::DocumentKind::literal(crate::DOCUMENT_SOURCE),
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
                retrowork_platform::DocumentKind::literal(crate::DOCUMENT_SOURCE),
                path.to_str().unwrap(),
            );
            // Running any command lets the platform process the open request.
            platform
                .execute(
                    &retrowork_platform::CommandId::literal(
                        retrowork_platform::core::COMMAND_CLEAR_OUTPUT,
                    ),
                    None,
                )
                .unwrap();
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

        report_in_worker(&pending, &AtomicBool::new(false));
        assert_eq!(
            drain(&mut platform),
            1,
            "one callback serves the whole batch"
        );
        for (number, document) in documents.borrow().iter().enumerate() {
            let session = document.editing.borrow().clone().unwrap();
            assert_eq!(session.text(), format!("contents {number}"));
            assert!(
                document.monitor.take().is_none(),
                "each observation was applied"
            );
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
        let document = SourceDocument::new(Weak::new(), Monitor::new(None, Inbox::default()));
        let buffer = Arc::downgrade(&document.text.borrow());
        let delivery = Arc::downgrade(&document.delivery);
        drop(document);
        assert!(buffer.upgrade().is_none());
        assert!(delivery.upgrade().is_none());
    }
}
