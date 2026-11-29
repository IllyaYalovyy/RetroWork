//! The language servers of the application: which server handles which open
//! document, their lifecycle, and the requests waiting for an answer.
//!
//! Everything here runs on the UI thread. Connections do the I/O.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
    rc::Rc,
};

use lsp_server::{ErrorCode, Notification, RequestId, Response};
use lsp_types::{
    ClientCapabilities, ClientInfo, CodeActionClientCapabilities, CodeActionKind,
    CodeActionKindLiteralSupport, CodeActionLiteralSupport, CompletionClientCapabilities,
    CompletionItemCapability, DiagnosticSeverity, DidCloseTextDocumentParams,
    DocumentDiagnosticParams, DocumentDiagnosticReport, DocumentSymbolClientCapabilities,
    GeneralClientCapabilities, GotoCapability, HoverClientCapabilities, InitializeParams,
    InitializeResult, InitializedParams, MarkupKind, ParameterInformationSettings,
    PublishDiagnosticsClientCapabilities, PublishDiagnosticsParams, ReferenceClientCapabilities,
    RenameClientCapabilities, SignatureHelpClientCapabilities, SignatureInformationSettings,
    TextDocumentClientCapabilities, TextDocumentIdentifier, TextDocumentSyncCapability,
    TextDocumentSyncClientCapabilities, TextDocumentSyncKind, Uri, WorkspaceClientCapabilities,
    WorkspaceEditClientCapabilities, WorkspaceFolder,
    notification::{Cancel, DidCloseTextDocument, Initialized, Notification as _},
    request::{DocumentDiagnosticRequest, Initialize, Request as _},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, DocumentId, DocumentObserver, Inbox,
    ModuleResource, OutputLog, Registry, Severity, Shell, Tone,
    document_session::{Diagnostic, DocumentSession},
    task::ProcessSpec,
};
use serde_json::Value;

use crate::{
    ServerSpec,
    connection::{Connection, Event, Outgoing, Refused},
    edits::{Known, KnownDocument},
    roots::{Candidate, Roots},
    text::{self, Encoding},
};

/// Requests one server may have waiting for an answer. More are refused.
pub const MAX_PENDING_REQUESTS: usize = 64;

/// Diagnostics shown for one document. A server that publishes more has the
/// rest ignored.
pub const MAX_DIAGNOSTICS: usize = 1000;

/// Where users restart a server, for error messages.
const RESTART_HINT: &str = "Use Tools > Restart Language Servers to start it again.";

/// How a server is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerState {
    /// Started; it has not answered `initialize` yet.
    Starting,
    /// Answered `initialize`; documents are kept in sync.
    Ready,
    /// Stopped by an error, with the reason. It stays stopped until restarted.
    Failed(String),
}

impl fmt::Display for ServerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Starting => f.write_str("Starting"),
            Self::Ready => f.write_str("Ready"),
            Self::Failed(reason) => write!(f, "Failed: {reason}"),
        }
    }
}

/// One server, as shown to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerStatus {
    /// The [`ServerSpec::name`].
    pub name: String,
    /// The folder the server analyses.
    pub root: PathBuf,
    pub state: ServerState,
    /// Open documents the current process knows about.
    pub documents: usize,
    /// How many times the server was restarted.
    pub restarts: u32,
}

impl ServerStatus {
    /// Whether this is the server named `name` for the folder `root`, which
    /// together identify a server across restarts.
    pub fn is(&self, name: &str, root: &Path) -> bool {
        self.name == name && self.root == root
    }
}

/// Why a request has no result.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    /// No server handles the document: no server is registered for its file
    /// type, the file is not in a folder a server analyses, the document has
    /// no editing session, or its server does not accept document text.
    #[error("no language server handles this document")]
    NotServed,
    /// The server is starting or has failed.
    #[error("{name} is not ready: {state}")]
    NotReady { name: String, state: String },
    /// Too many requests are waiting, or the server is not reading.
    #[error("{0} is busy; try again")]
    Busy(String),
    /// The document changed, moved or closed before the answer arrived, so the
    /// answer describes text that no longer exists. Also returned at once when
    /// the document has edits its server does not accept.
    #[error("the document changed before the language server answered")]
    Outdated,
    /// The server stopped before it answered.
    #[error("{0}")]
    Stopped(String),
    /// The server answered with an error.
    #[error("the language server reported an error ({code}): {message}")]
    Server { code: i32, message: String },
}

/// Receives the answer to a request on the UI thread.
type Reply = Box<dyn FnOnce(Result<Value, RequestError>, &mut CommandContext<'_>)>;

/// A request that can be cancelled with [`LanguageServers::cancel`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestHandle {
    generation: u64,
    id: i32,
}

enum Pending {
    Initialize,
    /// A request about the text `revision` of `document` at `path`.
    Request {
        document: DocumentId,
        path: PathBuf,
        revision: u64,
        reply: Reply,
    },
}

/// The document notifications a server asked for in `initialize`.
#[derive(Clone, Copy, Default)]
struct Accepts {
    /// `didOpen` and `didClose`.
    opens: bool,
    /// `didChange`.
    changes: bool,
    /// `textDocument/diagnostic`, which asks for the diagnostics of the
    /// current text.
    pulls: bool,
}

impl Accepts {
    fn from_capabilities(result: &InitializeResult) -> Self {
        let pulls = result.capabilities.diagnostic_provider.is_some();
        match &result.capabilities.text_document_sync {
            Some(TextDocumentSyncCapability::Kind(kind)) => {
                let text = *kind != TextDocumentSyncKind::NONE;
                Self {
                    opens: text,
                    changes: text,
                    pulls,
                }
            }
            Some(TextDocumentSyncCapability::Options(options)) => Self {
                opens: options.open_close == Some(true),
                changes: options
                    .change
                    .is_some_and(|kind| kind != TextDocumentSyncKind::NONE),
                pulls,
            },
            None => Self {
                pulls,
                ..Self::default()
            },
        }
    }
}

/// One server for one root folder, across restarts.
struct Server {
    spec: Rc<ServerSpec>,
    root: PathBuf,
    /// The initialization options the current process started with.
    options: Value,
    /// Identifies the current process. Events of an earlier one are ignored.
    generation: u64,
    state: ServerState,
    connection: Option<Connection>,
    /// Waits for the reader to report that the old process was reaped.
    stopping: bool,
    /// A project close retires this entry as soon as the process is reaped.
    retiring: bool,
    pending: HashMap<RequestId, Pending>,
    accepts: Accepts,
    /// How the current process counts columns.
    encoding: Encoding,
    restarts: u32,
    /// Whether the user was told that the server is not reading.
    jam_reported: bool,
}

impl Server {
    /// Queues `message`, telling the user once if the server is not reading.
    /// A closing connection refuses silently; its end is reported separately.
    fn send(&mut self, message: Outgoing, output: &OutputLog) -> bool {
        let Some(connection) = &self.connection else {
            return false;
        };
        let result = connection.send(message);
        if result.is_ok() {
            self.jam_reported = false;
        } else if result == Err(Refused::Full) && !self.jam_reported {
            self.jam_reported = true;
            output.append(
                format!(
                    "{} for {} is not reading its input; document changes are sent when it catches up.",
                    self.spec.name,
                    self.root.display()
                ),
                Tone::Warning,
            );
        }
        result.is_ok()
    }

    fn label(&self) -> String {
        format!("{} for {}", self.spec.name, self.root.display())
    }
}

/// An open document and what its server has been told about it.
struct Tracked {
    path: PathBuf,
    candidate: Option<Candidate>,
    /// The server that handles it; `None` if none does.
    server: Option<usize>,
    uri: Option<Uri>,
    /// The process that received the text, or 0 before any did.
    generation: u64,
    /// The last version sent. Versions only grow.
    version: i32,
    /// The session revision of the text that was sent.
    revision: u64,
}

#[derive(Default)]
struct State {
    servers: Vec<Server>,
    documents: HashMap<DocumentId, Tracked>,
    roots: Roots,
    open_projects: HashSet<PathBuf>,
    /// The tab and path pairs retained when each project closed.
    closed_projects: HashMap<PathBuf, Vec<(DocumentId, PathBuf)>>,
    next_request: i32,
    next_generation: u64,
    closed: bool,
}

impl State {
    /// Removes a reaped server and repairs links to the swapped row.
    fn remove_server(&mut self, index: usize) {
        self.servers.swap_remove(index);
        for tracked in self.documents.values_mut() {
            if tracked.server == Some(index) {
                tracked.server = None;
            } else if tracked.server == Some(self.servers.len()) {
                tracked.server = Some(index);
            }
        }
    }

    fn update_roots(&mut self, inbox: &Inbox, output: &OutputLog) {
        self.roots.update(
            self.documents
                .values()
                .filter_map(|tracked| tracked.candidate.as_ref()),
            inbox,
            output,
        );
    }

    /// Only tabs retained at closure can keep a root suppressed. A pending
    /// lookup may still identify a retained tab as a member of the root.
    fn forget_unused_closed_projects(&mut self, shell: &Shell) {
        self.closed_projects.retain(|root, tabs| {
            tabs.retain(|(id, path)| {
                let Some(tab) = shell
                    .document(*id)
                    .filter(|tab| tab.backing_file() == Some(path))
                else {
                    return false;
                };
                match self.documents.get(id) {
                    Some(tracked) => tracked
                        .candidate
                        .as_ref()
                        .is_some_and(|candidate| self.roots.may_belong(candidate, root)),
                    None => tab.provider.loaded().is_none(),
                }
            });
            !tabs.is_empty()
        });
    }
}

/// The language servers of the application, offered as a service.
///
/// Adapters register a [`ServerSpec`] with [`Self::register`]. When a
/// document with an editing session is open whose file a spec handles, the
/// server for the file's root folder is started, and the document's text is
/// sent to it whenever it changes: full text, with a version that grows with
/// every change. Read-only documents have no session and are not sent.
pub struct LanguageServers {
    specs: Registry<Rc<ServerSpec>>,
    inbox: Inbox,
    state: RefCell<State>,
}

impl LanguageServers {
    pub(crate) fn new(cx: &ActivationContext<'_>) -> Self {
        Self {
            specs: Registry::new(cx.module().clone()),
            inbox: cx.inbox(),
            state: RefCell::default(),
        }
    }

    /// Adds a server for documents that `spec` handles. The registering module
    /// must depend on this one; its spec is removed when it stops.
    pub fn register(
        &self,
        cx: &mut ActivationContext<'_>,
        spec: ServerSpec,
    ) -> Result<(), ActivationError> {
        let name = spec.name.clone();
        self.specs.register(cx, &name, Rc::new(spec))
    }

    /// Servers of open projects and independently opened files.
    pub fn servers(&self) -> Vec<ServerStatus> {
        let state = self.state.borrow();
        let documents = |index: usize, generation: u64| {
            state
                .documents
                .values()
                .filter(|tracked| tracked.server == Some(index) && tracked.generation == generation)
                .count()
        };
        state
            .servers
            .iter()
            .enumerate()
            .filter(|(_, server)| !server.retiring)
            .map(|(index, server)| ServerStatus {
                name: server.spec.name.clone(),
                root: server.root.clone(),
                state: server.state.clone(),
                documents: if server.stopping {
                    0
                } else {
                    documents(index, server.generation)
                },
                restarts: server.restarts,
            })
            .collect()
    }

    /// Sends `method` to the server of `document` once it has the document's
    /// current text. `params` builds the parameters from the document's
    /// identifier. `reply` runs on the UI thread with the result, an error,
    /// or [`RequestError::Outdated`] if the document changed meanwhile; it
    /// never runs for a cancelled request.
    pub fn request(
        &self,
        shell: &Shell,
        document: DocumentId,
        method: &str,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        reply: impl FnOnce(Result<Value, RequestError>, &mut CommandContext<'_>) + 'static,
    ) -> Result<RequestHandle, RequestError> {
        self.documents_changed(shell);
        let session = session_of(shell, document).ok_or(RequestError::NotServed)?;
        let mut state = self.state.borrow_mut();
        let id = next_request(&mut state);
        let State {
            servers, documents, ..
        } = &mut *state;
        let tracked = documents.get(&document).ok_or(RequestError::NotServed)?;
        let (Some(index), Some(uri)) = (tracked.server, tracked.uri.clone()) else {
            return Err(RequestError::NotServed);
        };
        let server = &mut servers[index];
        if server.retiring {
            return Err(RequestError::NotServed);
        }
        if server.state == ServerState::Ready && !server.accepts.opens {
            return Err(RequestError::NotServed);
        }
        if server.state != ServerState::Ready {
            return Err(RequestError::NotReady {
                name: server.spec.name.clone(),
                state: server.state.to_string(),
            });
        }
        let revision = session.revision();
        if tracked.revision != revision && !server.accepts.changes {
            // The server only knows the text the document was opened with.
            return Err(RequestError::Outdated);
        }
        // The text did not fit in the queue, or too many requests wait.
        if tracked.generation != server.generation
            || tracked.revision != revision
            || server.pending.len() >= MAX_PENDING_REQUESTS
        {
            return Err(RequestError::Busy(server.spec.name.clone()));
        }
        let path = tracked.path.clone();
        let request = lsp_server::Request::new(
            RequestId::from(id),
            method.to_owned(),
            params(TextDocumentIdentifier { uri }),
        );
        if !server.send(Outgoing::Message(request.into()), shell.output()) {
            return Err(RequestError::Busy(server.spec.name.clone()));
        }
        server.pending.insert(
            RequestId::from(id),
            Pending::Request {
                document,
                path,
                revision,
                reply: Box::new(reply),
            },
        );
        Ok(RequestHandle {
            generation: server.generation,
            id,
        })
    }

    /// Why a request about `document` would be refused now. Busy servers
    /// and edits not yet sent are not judged.
    pub(crate) fn check(&self, document: DocumentId) -> Result<(), RequestError> {
        let state = self.state.borrow();
        let server = (state.documents.get(&document))
            .filter(|tracked| tracked.uri.is_some())
            .and_then(|tracked| state.servers.get(tracked.server?))
            .filter(|server| !server.retiring)
            .ok_or(RequestError::NotServed)?;
        match server.state {
            ServerState::Ready if server.accepts.opens => Ok(()),
            ServerState::Ready => Err(RequestError::NotServed),
            _ => Err(RequestError::NotReady {
                name: server.spec.name.clone(),
                state: server.state.to_string(),
            }),
        }
    }

    /// Asks the server of `document` for the diagnostics of its current text
    /// and shows them. An answer for text that changed meanwhile, and any
    /// error, is dropped; the server publishes for the newer text instead.
    fn pull(&self, shell: &Shell, document: DocumentId) {
        let (source, encoding) = {
            let state = self.state.borrow();
            let Some(server) = (state.documents.get(&document))
                .and_then(|tracked| state.servers.get(tracked.server?))
            else {
                return;
            };
            (server.spec.name.clone(), server.encoding)
        };
        let params = |text_document| DocumentDiagnosticParams {
            text_document,
            identifier: None,
            previous_result_id: None,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        // A refused request leaves the diagnostics to later publications.
        let _ = self.request(
            shell,
            document,
            DocumentDiagnosticRequest::METHOD,
            |identifier| serde_json::to_value(params(identifier)).expect("parameters serialize"),
            move |result, cx| {
                let report = result.ok().and_then(|value| {
                    serde_json::from_value::<DocumentDiagnosticReport>(value).ok()
                });
                if let (Some(DocumentDiagnosticReport::Full(report)), Some(session)) =
                    (report, session_of(cx.shell, document))
                {
                    let items = report.full_document_diagnostic_report.items;
                    show(&session, &source, encoding, items);
                }
            },
        );
    }

    /// Whether the server of `origin` has the current text of `target`,
    /// which is open with `revision`.
    pub(crate) fn has_text(&self, origin: DocumentId, target: DocumentId, revision: u64) -> bool {
        let state = self.state.borrow();
        let (Some(origin), Some(target)) =
            (state.documents.get(&origin), state.documents.get(&target))
        else {
            return false;
        };
        let Some(server) = origin.server.and_then(|index| state.servers.get(index)) else {
            return false;
        };
        target.server == origin.server
            && target.generation == server.generation
            && target.revision == revision
    }

    /// The open documents whose text the server of `origin` has, which an
    /// edit it answers with may change. Documents it was sent have the
    /// version it counted. Others, such as those of another server, are
    /// included when they have no unsaved edits, since the server reads them
    /// from disk; they have no version.
    pub(crate) fn known(&self, shell: &Shell, origin: DocumentId) -> Known {
        let state = self.state.borrow();
        let Some(index) = (state.documents.get(&origin)).and_then(|tracked| tracked.server) else {
            return Known::default();
        };
        let generation = state.servers[index].generation;
        let documents = (shell.documents().iter())
            .filter_map(|document| {
                let session = document.provider.session()?;
                let sent = (state.documents.get(&document.id)).filter(|tracked| {
                    tracked.server == Some(index) && tracked.generation == generation
                });
                let revision = session.revision();
                let version = match sent {
                    Some(tracked) => {
                        (tracked.revision == revision).then_some(Some(tracked.version))
                    }
                    None => (!session.status().dirty).then_some(None),
                };
                Some(KnownDocument {
                    document: document.id,
                    path: session.path(),
                    revision,
                    version: version?,
                })
            })
            .collect();
        Known(documents)
    }

    /// The folder the server of `document` analyses.
    pub(crate) fn root(&self, document: DocumentId) -> Option<PathBuf> {
        let state = self.state.borrow();
        let tracked = state.documents.get(&document)?;
        Some(state.servers.get(tracked.server?)?.root.clone())
    }

    /// How the server of `document` counts columns.
    pub(crate) fn encoding(&self, document: DocumentId) -> Encoding {
        let state = self.state.borrow();
        (state.documents.get(&document))
            .and_then(|tracked| state.servers.get(tracked.server?))
            .map_or_else(Encoding::default, |server| server.encoding)
    }

    /// Withdraws a request. Its reply is dropped without running, also if the
    /// server answers later, and the server is told it may stop working on it.
    pub fn cancel(&self, request: &RequestHandle) {
        let mut state = self.state.borrow_mut();
        let Some(server) =
            (state.servers.iter_mut()).find(|server| server.generation == request.generation)
        else {
            return;
        };
        if server
            .pending
            .remove(&RequestId::from(request.id))
            .is_some()
        {
            let cancel = Notification::new(
                Cancel::METHOD.into(),
                lsp_types::CancelParams {
                    id: lsp_types::NumberOrString::Number(request.id),
                },
            );
            if let Some(connection) = &server.connection {
                // Best effort: the reply is dropped whether or not this arrives.
                let _ = connection.send(Outgoing::Message(cancel.into()));
            }
        }
    }

    /// Restarts every server, or only the one named `only` for its root
    /// folder: the running process is stopped, its waiting requests end with
    /// [`RequestError::Stopped`], and a new process gets the open documents
    /// again. Other servers and their requests are left alone.
    pub(crate) fn restart(&self, only: Option<&ServerStatus>, cx: &mut CommandContext<'_>) {
        let mut replies = Vec::new();
        let mut restarted = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            for index in 0..state.servers.len() {
                let server = &state.servers[index];
                if server.retiring
                    || only.is_some_and(|only| !only.is(&server.spec.name, &server.root))
                {
                    continue;
                }
                let label = server.label();
                replies.extend(stop(
                    &mut state.servers[index],
                    &format!("{label} was restarted"),
                ));
                restart(&mut state, index, &self.inbox, cx.shell.output());
                restarted.push(label);
            }
        }
        cx.shell.set_status(match (only, restarted.as_slice()) {
            (Some(_), [label]) => format!("Restarting {label}"),
            _ => "Restarting language servers".into(),
        });
        finish(replies, cx);
    }

    /// Updates the project folders that keep workspace servers available.
    /// Closing a project stops its server and detaches its open documents
    /// until the project is reopened. Standalone roots need no open project.
    pub fn set_workspace_projects(
        &self,
        roots: impl IntoIterator<Item = PathBuf>,
        cx: &mut CommandContext<'_>,
    ) {
        let mut replies = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            if state.closed {
                return;
            }
            let previous = std::mem::replace(&mut state.open_projects, roots.into_iter().collect());
            let closed: Vec<_> = previous.difference(&state.open_projects).cloned().collect();
            for root in &closed {
                let retained = cx
                    .shell
                    .documents()
                    .iter()
                    .filter_map(|tab| {
                        let path = tab.backing_file()?;
                        let workspace = match state.documents.get(&tab.id) {
                            Some(tracked) => tracked
                                .candidate
                                .as_ref()
                                .is_some_and(|candidate| state.roots.may_belong(candidate, root)),
                            None => self
                                .candidate(path)
                                .is_some_and(|candidate| candidate.spec.workspace_root.is_some()),
                        };
                        workspace.then(|| (tab.id, path.to_owned()))
                    })
                    .collect();
                state.closed_projects.insert(root.clone(), retained);
            }
            let State {
                open_projects,
                closed_projects,
                ..
            } = &mut *state;
            closed_projects.retain(|root, _| !open_projects.contains(root));
            for index in (0..state.servers.len()).rev() {
                let server = &mut state.servers[index];
                if server.spec.workspace_root.is_none() {
                    continue;
                }
                if closed.contains(&server.root) {
                    let reason = format!("{} stopped because its project closed", server.label());
                    cx.shell
                        .trace_mut()
                        .record("language-server.project-closed", server.label());
                    server.retiring = true;
                    replies.extend(stop(server, &reason));
                    if !server.stopping {
                        state.remove_server(index);
                    }
                }
            }
        }
        finish(replies, cx);
        self.reconfigure(cx);
    }

    /// Restarts each server whose initialization options for its root
    /// differ from those its process started with, such as after the build
    /// configuration of its project changed. The new process gets the open
    /// documents again with their current, possibly unsaved, text.
    pub fn reconfigure(&self, cx: &mut CommandContext<'_>) {
        let mut replies = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            if state.closed {
                return;
            }
            for index in 0..state.servers.len() {
                let server = &state.servers[index];
                if server.retiring
                    || server.stopping && server.state == ServerState::Starting
                    || (server.spec.initialization_options)(&server.root) == server.options
                {
                    continue;
                }
                let reason = format!("{} was reconfigured", server.label());
                cx.shell.output().append(
                    format!("Restarting {}: its settings changed", server.label()),
                    Tone::Muted,
                );
                cx.shell
                    .trace_mut()
                    .record("language-server.reconfigured", server.label());
                replies.extend(stop(&mut state.servers[index], &reason));
                restart(&mut state, index, &self.inbox, cx.shell.output());
            }
        }
        finish(replies, cx);
    }

    /// Whether any server has been started, for the restart command.
    pub(crate) fn any(&self) -> bool {
        let state = self.state.borrow();
        state.servers.iter().any(|server| !server.retiring)
    }

    /// Installs a lookup result and lets the next document sync route it.
    pub(crate) fn root_resolved(&self, result: Result<PathBuf, String>, output: &OutputLog) {
        let mut state = self.state.borrow_mut();
        if !state.closed {
            state.roots.complete(result, output);
            state.update_roots(&self.inbox, output);
        }
    }

    /// Applies an event of the process with `generation`. Events of an earlier
    /// process of a restarted server are ignored. Events arrive in the
    /// background, so they report to the Output and the Language Servers view
    /// and leave the status bar to the user's own actions.
    pub(crate) fn handle(&self, generation: u64, event: Event, cx: &mut CommandContext<'_>) {
        let mut replies = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            let Some(index) =
                (state.servers.iter()).position(|server| server.generation == generation)
            else {
                return;
            };
            let output = cx.shell.output();
            if state.servers[index].stopping {
                if matches!(event, Event::Exited(_)) {
                    if state.servers[index].retiring {
                        // The document observer can route files for this root
                        // again once the old process no longer owns the slot.
                        state.remove_server(index);
                    } else {
                        let server = &mut state.servers[index];
                        server.stopping = false;
                        if server.state == ServerState::Starting {
                            start(&mut state, index, &self.inbox, output);
                        }
                    }
                }
                return;
            }
            let server = &mut state.servers[index];
            match event {
                Event::Response(response) => {
                    if let Some(reply) = answer(server, response, cx.shell, output) {
                        drop(state);
                        let (reply, result) = reply;
                        reply(result, cx);
                        return;
                    }
                }
                Event::Message { error, text } => output.append(
                    format!("{}: {text}", server.spec.name),
                    if error { Tone::Error } else { Tone::Warning },
                ),
                Event::Diagnostics(params) => {
                    if let Some(document) = publish(&state, index, params, cx.shell) {
                        drop(state);
                        self.pull(cx.shell, document);
                        return;
                    }
                }
                Event::Drained => {}
                Event::StartTimedOut => {
                    if server.state == ServerState::Starting {
                        let reason = format!(
                            "did not finish starting within {:?}",
                            server.spec.start_timeout
                        );
                        replies = fail(server, &reason, output);
                    }
                }
                Event::Exited(how) => {
                    if server.connection.is_some() {
                        replies = fail(server, &format!("stopped unexpectedly: {how}"), output);
                        server.stopping = false;
                    }
                }
            }
        }
        finish(replies, cx);
    }
}

impl DocumentObserver for LanguageServers {
    /// Starts servers for new documents and sends each server the text of its
    /// documents that opened, changed or closed since the last turn. Text that
    /// does not fit in a full queue is sent in a later turn, with the latest
    /// text.
    fn documents_changed(&self, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        if state.closed {
            return;
        }
        let mut open = HashSet::new();
        let mut changed = false;
        for document in shell.documents() {
            let Some(session) = document.provider.session() else {
                continue;
            };
            open.insert(document.id);
            changed |= self.track(&mut state, document.id, &session, shell.output());
        }
        let gone: Vec<DocumentId> = (state.documents.keys())
            .filter(|id| !open.contains(id))
            .copied()
            .collect();
        for document in gone {
            if close(&mut state, document, shell.output()) {
                state.documents.remove(&document);
                changed = true;
            }
        }
        if changed {
            state.update_roots(&self.inbox, shell.output());
        }
        state.forget_unused_closed_projects(shell);
        for document in shell.documents() {
            if let Some(session) = document.provider.session() {
                self.sync(&mut state, document.id, &session, shell.output());
            }
        }
    }
}

impl LanguageServers {
    /// Tracks an open or moved document before deciding which roots can run.
    fn track(
        &self,
        state: &mut State,
        id: DocumentId,
        session: &DocumentSession,
        output: &OutputLog,
    ) -> bool {
        let path = session.path();
        if state
            .documents
            .get(&id)
            .is_some_and(|tracked| tracked.path == path)
            || !close(state, id, output)
        {
            return false;
        }
        // A document saved under a new name keeps counting versions.
        let version = state
            .documents
            .get(&id)
            .map_or(0, |tracked| tracked.version);
        clear_diagnostics(session);
        let candidate = self.candidate(&path);
        let uri = candidate.as_ref().and_then(|_| file_uri(&path));
        state.documents.insert(
            id,
            Tracked {
                path,
                candidate,
                server: None,
                uri,
                generation: 0,
                version,
                revision: 0,
            },
        );
        true
    }

    /// Routes the document and sends its latest text once the server can accept it.
    fn sync(
        &self,
        state: &mut State,
        id: DocumentId,
        session: &DocumentSession,
        output: &OutputLog,
    ) {
        let tracked = &state.documents[&id];
        if tracked.path != session.path() {
            return;
        }
        if tracked.server.is_none()
            && tracked.uri.is_some()
            && let Some(candidate) = &tracked.candidate
            && let Some(root) = state.roots.get(candidate)
            && (candidate.spec.workspace_root.is_none()
                || !state.closed_projects.contains_key(root))
            && let Some(index) = self.route(state, Rc::clone(&candidate.spec), root.clone(), output)
        {
            state.documents.get_mut(&id).expect("tracked above").server = Some(index);
        }
        let State {
            servers, documents, ..
        } = state;
        let tracked = documents.get_mut(&id).expect("tracked above");
        let (Some(index), Some(uri)) = (tracked.server, tracked.uri.clone()) else {
            return;
        };
        let server = &mut servers[index];
        // Diagnostics of a process that stopped are no longer maintained.
        if server.stopping
            || server.state != ServerState::Ready
            || tracked.generation != server.generation
        {
            clear_diagnostics(session);
        }
        if server.stopping || server.state != ServerState::Ready || !server.accepts.opens {
            return;
        }
        let revision = session.revision();
        let version = tracked.version + 1;
        let message = if tracked.generation != server.generation {
            Outgoing::Open {
                uri,
                language: server.spec.language_id.clone(),
                version,
                text: session.text(),
            }
        } else if tracked.revision != revision && server.accepts.changes {
            Outgoing::Change {
                uri,
                version,
                text: session.text(),
            }
        } else {
            return;
        };
        if server.send(message, output) {
            tracked.version = version;
            tracked.generation = server.generation;
            tracked.revision = revision;
        }
    }

    fn candidate(&self, path: &Path) -> Option<Candidate> {
        let extension = path.extension()?.to_str()?;
        let spec = (self.specs.values().into_iter())
            .find(|spec| spec.extensions.iter().any(|known| known == extension))?;
        let folder = (spec.root)(path)?;
        Some(Candidate::new(spec, folder))
    }

    /// Reuses or starts the server for this adapter and resolved root.
    /// Returns none while a closed project's process is still being reaped.
    fn route(
        &self,
        state: &mut State,
        spec: Rc<ServerSpec>,
        root: PathBuf,
        output: &OutputLog,
    ) -> Option<usize> {
        if let Some((index, server)) = state
            .servers
            .iter()
            .enumerate()
            .find(|(_, server)| server.spec.name == spec.name && server.root == root)
        {
            return (!server.retiring).then_some(index);
        }
        state.servers.push(Server {
            spec,
            root,
            options: Value::Null,
            generation: 0,
            state: ServerState::Starting,
            connection: None,
            stopping: false,
            retiring: false,
            pending: HashMap::new(),
            accepts: Accepts::default(),
            encoding: Encoding::default(),
            restarts: 0,
            jam_reported: false,
        });
        let index = state.servers.len() - 1;
        start(state, index, &self.inbox, output);
        Some(index)
    }
}

impl ModuleResource for LanguageServers {
    /// Stops every server without waiting; their processes end within the
    /// grace period of a stopping connection.
    fn shutdown(&self) {
        let mut state = self.state.borrow_mut();
        state.closed = true;
        state.roots.cancel();
        for server in &mut state.servers {
            server.connection.take();
            server.pending.clear();
        }
    }
}

/// Shows the diagnostics that the server at `index` published for one of
/// its documents, if they describe the text the document has now: the
/// process was sent the document under its current path, the document has
/// not changed since the last text sent, and a version, if given, is the
/// version of that text. Other diagnostics are stale and dropped.
///
/// Returns the document when the diagnostics were for older text and the
/// server can be asked for current ones. A server may publish nothing
/// more for the current text when its diagnostics did not change, so without
/// asking the document would keep the diagnostics of an even older text.
fn publish(
    state: &State,
    index: usize,
    params: PublishDiagnosticsParams,
    shell: &Shell,
) -> Option<DocumentId> {
    let server = &state.servers[index];
    let (generation, encoding, pulls) = (server.generation, server.encoding, server.accepts.pulls);
    let source = server.spec.name.clone();
    let (&id, tracked) = state.documents.iter().find(|(_, tracked)| {
        tracked.server == Some(index)
            && tracked.generation == generation
            && tracked.uri.as_ref() == Some(&params.uri)
    })?;
    let session = session_of(shell, id).filter(|session| session.path() == tracked.path)?;
    let synced = session.revision() == tracked.revision;
    match params.version {
        Some(version) if version > tracked.version => return None,
        Some(version) if version < tracked.version || !synced => return pulls.then_some(id),
        None if !synced => return pulls.then_some(id),
        _ => {}
    }
    show(&session, &source, encoding, params.diagnostics);
    None
}

/// Puts a server's diagnostics on the session, converted to points of its
/// text and sorted by place, at most [`MAX_DIAGNOSTICS`] of them.
fn show(
    session: &DocumentSession,
    source: &str,
    encoding: Encoding,
    diagnostics: Vec<lsp_types::Diagnostic>,
) {
    let text = session.text();
    let mut diagnostics: Vec<Diagnostic> = (diagnostics.into_iter().take(MAX_DIAGNOSTICS))
        .map(|diagnostic| Diagnostic {
            start: text::point(Some(&text), diagnostic.range.start, encoding),
            end: text::point(Some(&text), diagnostic.range.end, encoding),
            severity: match diagnostic.severity {
                Some(DiagnosticSeverity::ERROR) | None => Severity::Error,
                Some(DiagnosticSeverity::WARNING) => Severity::Warning,
                Some(_) => Severity::Note,
            },
            message: diagnostic.message,
            source: diagnostic.source.unwrap_or_else(|| source.to_owned()),
        })
        .collect();
    // Editors and lists expect them in the order of the text.
    diagnostics.sort_by_key(|diagnostic| (diagnostic.start, diagnostic.end));
    session.set_diagnostics(diagnostics);
}

/// Removes a document's diagnostics, if it has any.
fn clear_diagnostics(session: &DocumentSession) {
    if !session.diagnostics().is_empty() {
        session.set_diagnostics(Vec::new());
    }
}

/// Tells the server that `document` closed, if it was told about it. Returns
/// `false` if the message did not fit in the queue; try again later.
fn close(state: &mut State, document: DocumentId, output: &OutputLog) -> bool {
    let State {
        servers, documents, ..
    } = state;
    let Some(tracked) = documents.get(&document) else {
        return true;
    };
    let (Some(index), Some(uri)) = (tracked.server, tracked.uri.clone()) else {
        return true;
    };
    let server = &mut servers[index];
    if server.stopping
        || tracked.generation != server.generation
        || server.state != ServerState::Ready
    {
        return true;
    }
    let params = DidCloseTextDocumentParams {
        text_document: TextDocumentIdentifier { uri },
    };
    let message = Notification::new(DidCloseTextDocument::METHOD.into(), params);
    server.send(Outgoing::Message(message.into()), output)
}

/// Starts a new process for the server at `index`, which must have none.
fn start(state: &mut State, index: usize, inbox: &Inbox, output: &OutputLog) {
    state.next_generation += 1;
    let generation = state.next_generation;
    let id = RequestId::from(next_request(state));
    let server = &mut state.servers[index];
    server.generation = generation;
    server.state = ServerState::Starting;
    server.options = (server.spec.initialization_options)(&server.root);
    server.accepts = Accepts::default();
    server.encoding = Encoding::default();
    server.jam_reported = false;
    let Some(root_uri) = file_uri(&server.root) else {
        fail(
            server,
            "cannot be started: its folder has no file URI",
            output,
        );
        return;
    };
    let initialize = lsp_server::Request::new(
        id.clone(),
        Initialize::METHOD.into(),
        initialize_params(&server.root, root_uri, server.options.clone()),
    );
    let process =
        ProcessSpec::new(&server.spec.program, &server.root).args(server.spec.args.iter().cloned());
    let inbox = inbox.clone();
    let deliver = move |event: Event| {
        let _ = inbox.post_blocking(Box::new(move |cx| {
            if let Some(servers) = cx.services.get::<LanguageServers>() {
                servers.handle(generation, event, cx);
            }
        }));
    };
    match Connection::start(
        &process,
        initialize.into(),
        server.spec.start_timeout,
        deliver,
    ) {
        Ok(connection) => {
            server.connection = Some(connection);
            server.pending.insert(id, Pending::Initialize);
            output.append(format!("Starting {}", server.label()), Tone::Muted);
        }
        Err(error) => {
            let reason = format!("cannot be started: {error}. {}", server.spec.install_hint);
            fail(server, reason.trim_end(), output);
        }
    }
}

/// Stops the server's process and returns the replies of its waiting
/// requests, which end with `reason`. Run them with [`finish`].
fn stop(server: &mut Server, reason: &str) -> Vec<(Reply, Result<Value, RequestError>)> {
    server.stopping |= server.connection.take().is_some();
    server
        .pending
        .drain()
        .filter_map(|(_, pending)| match pending {
            Pending::Request { reply, .. } => {
                Some((reply, Err(RequestError::Stopped(reason.to_owned()))))
            }
            Pending::Initialize => None,
        })
        .collect()
}

/// Serializes replacement with shutdown so a root never has two processes.
fn restart(state: &mut State, index: usize, inbox: &Inbox, output: &OutputLog) {
    let server = &mut state.servers[index];
    server.restarts += 1;
    server.state = ServerState::Starting;
    if !server.stopping {
        start(state, index, inbox, output);
    }
}

/// Stops a server because of an error and tells the user how to recover.
fn fail(
    server: &mut Server,
    reason: &str,
    output: &OutputLog,
) -> Vec<(Reply, Result<Value, RequestError>)> {
    let message = format!("{} {reason}. {RESTART_HINT}", server.label());
    output.append(&message, Tone::Error);
    server.state = ServerState::Failed(reason.to_owned());
    stop(server, &message)
}

/// Runs replies after the service's state is released, so they may use it.
fn finish(replies: Vec<(Reply, Result<Value, RequestError>)>, cx: &mut CommandContext<'_>) {
    for (reply, result) in replies {
        reply(result, cx);
    }
}

/// Matches a response with its request. Returns the reply to run, or `None`
/// for responses to cancelled or unknown requests and for `initialize`.
fn answer(
    server: &mut Server,
    response: Response,
    shell: &Shell,
    output: &OutputLog,
) -> Option<(Reply, Result<Value, RequestError>)> {
    match server.pending.remove(&response.id)? {
        Pending::Initialize => {
            let result = response
                .response_result
                .map_err(|error| format!("refused to start: {}", error.message))
                .and_then(|result| {
                    serde_json::from_value::<InitializeResult>(result)
                        .map_err(|error| format!("sent an invalid initialize result: {error}"))
                });
            match result {
                Ok(result) => {
                    server.accepts = Accepts::from_capabilities(&result);
                    server.encoding =
                        Encoding::chosen(result.capabilities.position_encoding.as_ref());
                    server.state = ServerState::Ready;
                    let initialized =
                        Notification::new(Initialized::METHOD.into(), InitializedParams {});
                    server.send(Outgoing::Message(initialized.into()), output);
                    if let Some(connection) = &mut server.connection {
                        connection.started();
                    }
                    output.append(format!("{} is ready", server.label()), Tone::Muted);
                }
                Err(reason) => {
                    // A failed start has no waiting requests.
                    fail(server, &reason, output);
                }
            }
            None
        }
        Pending::Request {
            document,
            path,
            revision,
            reply,
        } => {
            let current =
                session_of(shell, document).map(|session| (session.revision(), session.path()));
            // Save As keeps the revision, so the path tells a moved document apart.
            let result = if current != Some((revision, path)) {
                Err(RequestError::Outdated)
            } else {
                response.response_result.map_err(|error| match error.code {
                    code if code == ErrorCode::ContentModified as i32 => RequestError::Outdated,
                    code => RequestError::Server {
                        code,
                        message: error.message,
                    },
                })
            };
            Some((reply, result))
        }
    }
}

fn initialize_params(root: &Path, root_uri: Uri, options: Value) -> InitializeParams {
    let name = root.file_name().map_or_else(
        || root.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    InitializeParams {
        process_id: Some(std::process::id()),
        workspace_folders: Some(vec![WorkspaceFolder {
            uri: root_uri,
            name,
        }]),
        initialization_options: Some(options),
        capabilities: ClientCapabilities {
            text_document: Some(TextDocumentClientCapabilities {
                synchronization: Some(TextDocumentSyncClientCapabilities {
                    dynamic_registration: Some(false),
                    will_save: Some(false),
                    will_save_wait_until: Some(false),
                    did_save: Some(false),
                }),
                publish_diagnostics: Some(PublishDiagnosticsClientCapabilities {
                    version_support: Some(true),
                    ..PublishDiagnosticsClientCapabilities::default()
                }),
                definition: Some(GotoCapability {
                    dynamic_registration: Some(false),
                    link_support: Some(true),
                }),
                references: Some(ReferenceClientCapabilities {
                    dynamic_registration: Some(false),
                }),
                document_symbol: Some(DocumentSymbolClientCapabilities {
                    hierarchical_document_symbol_support: Some(true),
                    ..DocumentSymbolClientCapabilities::default()
                }),
                completion: Some(CompletionClientCapabilities {
                    completion_item: Some(CompletionItemCapability {
                        snippet_support: Some(false),
                        documentation_format: Some(vec![MarkupKind::PlainText]),
                        ..CompletionItemCapability::default()
                    }),
                    ..CompletionClientCapabilities::default()
                }),
                hover: Some(HoverClientCapabilities {
                    content_format: Some(vec![MarkupKind::PlainText]),
                    ..HoverClientCapabilities::default()
                }),
                signature_help: Some(SignatureHelpClientCapabilities {
                    signature_information: Some(SignatureInformationSettings {
                        documentation_format: Some(vec![MarkupKind::PlainText]),
                        parameter_information: Some(ParameterInformationSettings {
                            label_offset_support: Some(false),
                        }),
                        active_parameter_support: Some(true),
                    }),
                    ..SignatureHelpClientCapabilities::default()
                }),
                rename: Some(RenameClientCapabilities {
                    prepare_support: Some(false),
                    ..RenameClientCapabilities::default()
                }),
                code_action: Some(CodeActionClientCapabilities {
                    code_action_literal_support: Some(CodeActionLiteralSupport {
                        code_action_kind: CodeActionKindLiteralSupport {
                            value_set: [
                                CodeActionKind::EMPTY,
                                CodeActionKind::QUICKFIX,
                                CodeActionKind::REFACTOR,
                                CodeActionKind::REFACTOR_EXTRACT,
                                CodeActionKind::REFACTOR_INLINE,
                                CodeActionKind::REFACTOR_REWRITE,
                                CodeActionKind::SOURCE,
                                CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                            ]
                            .map(|kind| kind.as_str().to_owned())
                            .to_vec(),
                        },
                    }),
                    ..CodeActionClientCapabilities::default()
                }),
                ..TextDocumentClientCapabilities::default()
            }),
            workspace: Some(WorkspaceClientCapabilities {
                workspace_edit: Some(WorkspaceEditClientCapabilities {
                    document_changes: Some(true),
                    ..WorkspaceEditClientCapabilities::default()
                }),
                ..WorkspaceClientCapabilities::default()
            }),
            general: Some(GeneralClientCapabilities {
                position_encodings: Some(Encoding::offered()),
                ..GeneralClientCapabilities::default()
            }),
            ..ClientCapabilities::default()
        },
        client_info: Some(ClientInfo {
            name: "RetroWork".into(),
            version: Some(env!("CARGO_PKG_VERSION").into()),
        }),
        ..InitializeParams::default()
    }
}

/// A new request number. Numbers stay positive; after wrapping, the oldest
/// requests are long answered.
fn next_request(state: &mut State) -> i32 {
    state.next_request = state.next_request.checked_add(1).unwrap_or(1);
    state.next_request
}

fn session_of(shell: &Shell, document: DocumentId) -> Option<DocumentSession> {
    shell.document(document)?.provider.session()
}

/// The path of a `file:` URI.
pub(crate) fn path_of(uri: &Uri) -> Option<PathBuf> {
    url::Url::parse(uri.as_str()).ok()?.to_file_path().ok()
}

/// The `file:` URI of an absolute path.
pub(crate) fn file_uri(path: &Path) -> Option<Uri> {
    url::Url::from_file_path(path).ok()?.as_str().parse().ok()
}
