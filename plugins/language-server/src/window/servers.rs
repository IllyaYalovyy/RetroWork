//! The language servers of the application: which server handles which open
//! document, their lifecycle, and the requests waiting for an answer.
//!
//! Everything here runs on the UI thread. Connections do the I/O.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    fmt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use lsp_server::{ErrorCode, Notification, RequestId, Response};
use lsp_types::{
    ClientCapabilities, ClientInfo, CodeActionCapabilityResolveSupport,
    CodeActionClientCapabilities, CodeActionKind, CodeActionKindLiteralSupport,
    CodeActionLiteralSupport, CompletionClientCapabilities, CompletionItemCapability,
    CompletionItemCapabilityResolveSupport, CompletionItemTag, DiagnosticSeverity,
    DocumentDiagnosticParams, DocumentDiagnosticReport, DocumentHighlightClientCapabilities,
    DocumentSymbolClientCapabilities, GeneralClientCapabilities, GotoCapability,
    HoverClientCapabilities, InitializeParams, InitializeResult, InitializedParams,
    InlayHintClientCapabilities, InsertTextMode, InsertTextModeSupport, MarkupKind, NumberOrString,
    ParameterInformationSettings, PublishDiagnosticsClientCapabilities, PublishDiagnosticsParams,
    ReferenceClientCapabilities, RenameClientCapabilities, SignatureHelpClientCapabilities,
    SignatureInformationSettings, TagSupport, TextDocumentClientCapabilities,
    TextDocumentIdentifier, TextDocumentSyncCapability, TextDocumentSyncClientCapabilities,
    TextDocumentSyncKind, Uri, WorkspaceClientCapabilities, WorkspaceEditClientCapabilities,
    WorkspaceFolder,
    notification::{Cancel, Initialized, Notification as _},
    request::{
        CallHierarchyIncomingCalls, CodeActionResolveRequest, DocumentDiagnosticRequest,
        ExecuteCommand, GotoImplementation, Initialize, References, Rename, Request as _,
        WillRenameFiles, WorkspaceSymbolRequest,
    },
};
use retrowork_editor::SourceLanguages;
use retrowork_host::{
    RawPath,
    task::{ProcessSpec, STDERR_TAIL_LINES},
    work::Told,
};
use retrowork_platform::{
    ActivationContext, ActivationError, Alarm, Caller, CommandContext, Contributed,
    DiagnosticDetails, Document, DocumentId, DocumentObserver, EditorText, Inbox, ModuleResource,
    OutputLog, Registry, RelatedInformation, Severity, Shell, StatusLabel, StatusPart,
    StatusProgress, TextLine, TextModel, TextPoint, Tone,
    changes::TextChange,
    document_session::{Diagnostic, DocumentSession},
    host::{Host, Running},
};
use ropey::Rope;
use serde_json::Value;

use crate::{
    ServerProcess, ServerSpec,
    connection::{Ended, Event, Outgoing, Refused, short_text},
    roots::FindFolders,
    text::{self, Encoding},
    window::{
        AnalysisHealth, AnalysisStatus, DocumentedItemOf, FormattingHint, StatusNotification,
        answers::Abilities,
        assist::Assist,
        connection::Connection,
        edits::{Known, KnownDocument},
        progress::Progress,
        roots::{Candidate, Roots},
    },
};

/// Requests one server may have waiting for an answer. More are refused.
pub const MAX_PENDING_REQUESTS: usize = 64;

/// The part of a text that is read for the program that runs it, in characters. Linux
/// itself reads no more of the first line.
const MAX_FIRST_LINE: usize = 256;

/// How long an interactive request waits when the server has reported no work.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

/// Maximum time for workspace probes and requests overlapping reported work.
const LOADING_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a search through the whole project may take. The first one for a
/// name that is used everywhere makes the server analyze most of the code.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);

const MAX_TRACE_LINES: usize = 128;

/// The error of a server that gave up on a request because something changed.
const INTERRUPTED: i32 = ErrorCode::ContentModified as i32;

/// Diagnostics shown for one document. A server that publishes more has the
/// rest ignored.
pub const MAX_DIAGNOSTICS: usize = 1000;

/// Where users restart a server, for error messages.
const RESTART_HINT: &str = "Use Tools > Restart Language Servers to start it again.";
/// How often a server that stops by itself is started again within
/// [`CRASH_WINDOW`]. After that it is up to the user.
const MAX_CRASHES: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(3 * 60);

/// What a ready server advertises about the organize-imports source action.
pub(crate) enum OrganizeImports {
    Supported,
    Unsupported,
    Unspecified {
        generation: u64,
        analysis_cycle: u64,
        loading: bool,
    },
}

/// How a server is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerState {
    /// Started; it has not answered `initialize` yet.
    Starting,
    /// Answered `initialize`; documents are kept in sync.
    Ready,
    /// The most recent failure. A running server can recover on a fresh reply.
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
    /// What the server is doing now.
    pub state: ServerState,
    /// Reduced analysis capability and the reason reported by the running server.
    pub warning: Option<String>,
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

/// A failed workspace lookup that can be retried for an open source file.
pub struct WorkspaceFailure {
    /// Adapter name.
    pub name: String,
    /// Candidate folder whose lookup failed.
    pub folder: PathBuf,
    /// The resolver's reason for the failure.
    pub reason: String,
}

/// The server revision and position format used for a workspace query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceAnalysis {
    revision: (u64, u64, u64, u64),
    /// How this server counts source columns.
    pub encoding: Encoding,
}

/// What a server said about a request. A server that understood it but cannot do it,
/// such as a rename to a name with a space, needs no more words than its own.
fn refusal(code: i32, message: &str) -> String {
    const REFUSED: [i32; 2] = [
        ErrorCode::InvalidParams as i32,
        ErrorCode::RequestFailed as i32,
    ];
    if REFUSED.contains(&code) {
        message.to_owned()
    } else {
        format!("the language server reported an error ({code}): {message}")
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
    /// Analysis was still loading and an answer would be premature or empty.
    #[error("{0} is loading; results may be incomplete. Try again when analysis is ready")]
    Loading(String),
    /// The server has failed.
    #[error("{name} is not ready: {state}")]
    NotReady {
        /// The server's name.
        name: String,
        /// The server's state, in words.
        state: String,
    },
    /// Too many requests are waiting, or the server is not reading.
    #[error("{0} is busy; try again")]
    Busy(String),
    /// The server did not advertise the requested method.
    #[error("{name} does not advertise support for {method}")]
    Unsupported {
        /// The server's name.
        name: String,
        /// The protocol method that was requested.
        method: String,
    },
    /// The document changed, moved or closed before the answer arrived, so the
    /// answer describes text that no longer exists. Also returned at once when
    /// the document has edits its server does not accept.
    #[error("the document changed before the language server answered")]
    Outdated,
    /// The server stopped before it answered.
    #[error("{0}")]
    Stopped(String),
    /// A request expired. The server is available for retry or restart.
    #[error("{0}")]
    TimedOut(String),
    /// The server answered with an error.
    #[error("{}", refusal(*code, message))]
    Server {
        /// The protocol error code.
        code: i32,
        /// The server's error message.
        message: String,
    },
}

/// A protocol result with the loading context needed to present it.
pub(crate) struct Answered {
    pub(crate) value: Value,
    /// Server name when the request overlapped work-done progress.
    pub(crate) loading: Option<String>,
}

type Reply = Box<dyn FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>)>;
type Finished = (Reply, Result<Answered, RequestError>);
/// Closed files that a request needs open, with their exact texts, and the process that
/// it is for.
type Overlay = (u64, Vec<(PathBuf, Rope)>);
/// The same with the name of the language of each file.
type NamedOverlay = (u64, Vec<(PathBuf, &'static str, Rope)>);

/// Names a server: its adapter and the folder that it analyses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerKey {
    pub(crate) name: String,
    root: PathBuf,
}

/// A server that can be asked. It differs from an earlier one if the server may give
/// other answers now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Serving {
    pub(crate) root: PathBuf,
    pub(crate) encoding: Encoding,
    /// The process.
    pub(crate) generation: u64,
    /// Whether it still reads the project, so that an answer may lack something.
    pub(crate) is_loading: bool,
    analysis_cycle: u64,
    source_changes: u64,
}

/// A request that can be cancelled with [`LanguageServers::cancel`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestHandle {
    generation: u64,
    id: i32,
}

/// What a server is asked.
struct Question {
    /// The document that it is about, with its path and its revision, unless it is about
    /// the whole workspace.
    document: Option<(DocumentId, PathBuf, u64)>,
    method: String,
    params: Value,
    /// Whether the user does not wait for the answer.
    background: bool,
}

enum Pending {
    Initialize {
        /// When it is given up.
        until: Instant,
    },
    Request {
        question: Question,
        asked: Instant,
        /// How long the answer may take. A command may take as long as its work does, and
        /// as long as the user looks at the changes that it asks for.
        limit: Option<Duration>,
        loading: bool,
        reply: Reply,
    },
}

impl Pending {
    /// When it is given up, if ever.
    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Initialize { until } => Some(*until),
            Self::Request { asked, limit, .. } => limit.map(|limit| *asked + limit),
        }
    }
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
    /// Selection made by the workspace worker before a project is open.
    standalone: Option<Result<ProcessSpec, String>>,
    /// Waits for a fresh standalone lookup before replacing the process.
    awaiting_lookup: bool,
    /// The launch last attempted for this server.
    launch: Option<Result<ProcessSpec, String>>,
    /// Identifies the current process. Events of an earlier one are ignored.
    generation: u64,
    state: ServerState,
    /// Present until the end of the process was told.
    connection: Option<Connection>,
    /// The process was asked to end, and nothing else is expected of it.
    stopping: bool,
    /// A project close retires this entry as soon as the process is reaped.
    retiring: bool,
    /// A document moved away. Recheck whether anything still needs this server.
    retire_if_unused: bool,
    /// Keeps the last diagnostics while a workspace replacement opens its documents.
    refreshing: bool,
    pending: HashMap<RequestId, Pending>,
    /// The kinds of requests that this process has answered.
    answered: HashSet<String>,
    /// Rings when something of this server is due.
    alarm: Rc<Alarm>,
    /// Earliest requested wake-up for document observers.
    observer_wake: Option<Instant>,
    /// Closed documents kept in sync until the retry answers or is cancelled.
    overlay: Option<(RequestId, Vec<Uri>)>,
    /// Last interactive timeout on this process, with the time it was reported.
    timeout: Option<(Instant, String)>,
    progress: Progress,
    analysis_status: Option<AnalysisStatus>,
    /// Whether the workspace changed since the process was asked to read it.
    reload_wanted: bool,
    /// Counts transitions from idle to active work within this process.
    analysis_cycle: u64,
    /// Invalidates semantic colors without invalidating other analysis results.
    semantic_refreshes: u64,
    source_changes: u64,
    trace: VecDeque<String>,
    /// The last lines of the error output.
    stderr: Vec<String>,
    accepts: Accepts,
    capabilities: lsp_types::ServerCapabilities,
    /// How the current process counts columns.
    encoding: Encoding,
    restarts: u32,
    /// When a process was replaced because it stopped by itself, oldest first.
    crashes: Vec<Instant>,
    /// Whether the user was told that the server is not reading.
    jam_reported: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SemanticEpoch {
    generation: u64,
    analysis_cycle: u64,
    refreshes: u64,
}

impl Server {
    fn workspace_analysis(&self) -> Result<WorkspaceAnalysis, RequestError> {
        if self.state != ServerState::Ready || self.stopping {
            return Err(self.not_ready());
        }
        if self.progress.is_active() {
            return Err(RequestError::Loading(self.spec.name.clone()));
        }
        Ok(WorkspaceAnalysis {
            revision: (
                self.generation,
                self.analysis_cycle,
                self.semantic_refreshes,
                self.source_changes,
            ),
            encoding: self.encoding,
        })
    }

    fn semantic_epoch(&self) -> SemanticEpoch {
        SemanticEpoch {
            generation: self.generation,
            analysis_cycle: self.analysis_cycle,
            refreshes: self.semantic_refreshes,
        }
    }

    fn process(&self) -> Result<ProcessSpec, String> {
        self.spec
            .process
            .as_ref()
            .and_then(|process| process(&self.root))
            .or_else(|| self.standalone.clone())
            .unwrap_or_else(|| {
                Ok(ProcessSpec::new(&self.spec.program, &self.root)
                    .args(self.spec.args.iter().cloned()))
            })
    }

    /// Whether a process started now would be like the one that runs.
    fn is_current(&self) -> bool {
        let process = self.process();
        (self.spec.initialization_options)(&self.root, process.as_ref().ok()) == self.options
            && (self.spec.process.is_none() || self.launch.as_ref() == Some(&process))
    }

    /// Whether the running process can read its workspace again, so that it
    /// need not be replaced after a change.
    fn can_reload(&self) -> bool {
        self.spec.reload_request.is_some()
            && matches!(self.state, ServerState::Starting | ServerState::Ready)
            && !self.stopping
            && self.is_current()
    }

    /// Checks the static capabilities for commands the workbench provides.
    /// Other methods, including adapter requests, keep their own policy.
    fn check_method(&self, method: &str) -> Result<(), RequestError> {
        use lsp_types::{request::*, *};

        let caps = &self.capabilities;
        let supported = match method {
            crate::window::assist::replace::METHOD => (caps.experimental.as_ref())
                .is_some_and(|caps| caps.get("ssr") == Some(&true.into())),
            SemanticTokensFullRequest::METHOD => {
                crate::window::semantic::full_options(caps).is_some()
            }
            GotoDefinition::METHOD => matches!(
                caps.definition_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            GotoDeclaration::METHOD => matches!(
                caps.declaration_provider,
                Some(
                    DeclarationCapability::Simple(true)
                        | DeclarationCapability::Options(_)
                        | DeclarationCapability::RegistrationOptions(_)
                )
            ),
            GotoTypeDefinition::METHOD => matches!(
                caps.type_definition_provider,
                Some(
                    TypeDefinitionProviderCapability::Simple(true)
                        | TypeDefinitionProviderCapability::Options(_)
                )
            ),
            GotoImplementation::METHOD => matches!(
                caps.implementation_provider,
                Some(
                    ImplementationProviderCapability::Simple(true)
                        | ImplementationProviderCapability::Options(_)
                )
            ),
            CallHierarchyPrepare::METHOD
            | CallHierarchyIncomingCalls::METHOD
            | CallHierarchyOutgoingCalls::METHOD => matches!(
                caps.call_hierarchy_provider,
                Some(
                    CallHierarchyServerCapability::Simple(true)
                        | CallHierarchyServerCapability::Options(_)
                )
            ),
            WorkspaceSymbolRequest::METHOD => matches!(
                caps.workspace_symbol_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            References::METHOD => matches!(
                caps.references_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            DocumentHighlightRequest::METHOD => matches!(
                caps.document_highlight_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            FoldingRangeRequest::METHOD => matches!(
                caps.folding_range_provider,
                Some(
                    FoldingRangeProviderCapability::Simple(true)
                        | FoldingRangeProviderCapability::FoldingProvider(_)
                        | FoldingRangeProviderCapability::Options(_)
                )
            ),
            DocumentDiagnosticRequest::METHOD => caps.diagnostic_provider.is_some(),
            DocumentSymbolRequest::METHOD => matches!(
                caps.document_symbol_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            InlayHintRequest::METHOD => matches!(
                caps.inlay_hint_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            Completion::METHOD => caps.completion_provider.is_some(),
            ResolveCompletionItem::METHOD => caps
                .completion_provider
                .as_ref()
                .is_some_and(|options| options.resolve_provider == Some(true)),
            SignatureHelpRequest::METHOD => caps.signature_help_provider.is_some(),
            HoverRequest::METHOD => matches!(
                caps.hover_provider,
                Some(HoverProviderCapability::Simple(true) | HoverProviderCapability::Options(_))
            ),
            Rename::METHOD => matches!(
                caps.rename_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            PrepareRenameRequest::METHOD => matches!(
                &caps.rename_provider,
                Some(OneOf::Right(options)) if options.prepare_provider == Some(true)
            ),
            WillRenameFiles::METHOD => (caps.workspace.as_ref())
                .and_then(|workspace| workspace.file_operations.as_ref())
                .is_some_and(|operations| operations.will_rename.is_some()),
            CodeActionRequest::METHOD => matches!(
                caps.code_action_provider,
                Some(
                    CodeActionProviderCapability::Simple(true)
                        | CodeActionProviderCapability::Options(_)
                )
            ),
            CodeActionResolveRequest::METHOD => matches!(
                &caps.code_action_provider,
                Some(CodeActionProviderCapability::Options(options))
                    if options.resolve_provider == Some(true)
            ),
            ExecuteCommand::METHOD => caps.execute_command_provider.is_some(),
            Formatting::METHOD => matches!(
                caps.document_formatting_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            RangeFormatting::METHOD => matches!(
                caps.document_range_formatting_provider,
                Some(OneOf::Left(true) | OneOf::Right(_))
            ),
            _ => true,
        };
        supported
            .then_some(())
            .ok_or_else(|| RequestError::Unsupported {
                name: self.spec.name.clone(),
                method: method.to_owned(),
            })
    }

    /// The connection to a process that was not asked to end.
    fn connection(&self) -> Option<&Connection> {
        self.connection.as_ref().filter(|_| !self.stopping)
    }

    /// Queues `message`, telling the user once if the server is not reading.
    /// A closing connection refuses silently; its end is reported separately.
    fn send(&mut self, message: Outgoing, output: &OutputLog) -> bool {
        let Some(connection) = self.connection() else {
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

    /// Sends the request `id` and keeps its `reply` until the answer comes. The files of
    /// `overlay` are opened for it.
    fn ask(
        &mut self,
        id: i32,
        question: Question,
        overlay: Option<NamedOverlay>,
        reply: Reply,
        output: &OutputLog,
    ) -> Result<RequestHandle, RequestError> {
        let busy = RequestError::Busy(self.spec.name.clone());
        if self.pending.len() >= MAX_PENDING_REQUESTS {
            return Err(busy);
        }
        let Question { method, params, .. } = &question;
        let request = lsp_server::Request::new(RequestId::from(id), method.clone(), params.clone());
        let mut uris = Vec::new();
        let outgoing = if let Some((generation, files)) = overlay {
            if self.generation != generation {
                return Err(RequestError::Outdated);
            }
            self.close_overlay();
            if self.overlay.is_some() {
                return Err(busy);
            }
            let mut messages = Vec::with_capacity(files.len() + 1);
            for (path, language, text) in files {
                let uri = file_uri(&path).ok_or(RequestError::NotServed)?;
                uris.push(uri.clone());
                messages.push(Outgoing::Open {
                    uri,
                    language: language.to_owned(),
                    version: crate::window::edits::OVERLAY_VERSION,
                    text: EditorText(text),
                });
            }
            messages.push(Outgoing::Message(request.into()));
            Outgoing::Batch(messages)
        } else {
            Outgoing::Message(request.into())
        };
        if !self.send(outgoing, output) {
            return Err(busy);
        }
        if !uris.is_empty() {
            self.overlay = Some((RequestId::from(id), uris));
        }
        let loading = self.progress.is_active() && method != DocumentDiagnosticRequest::METHOD;
        let mut limit = if searches_project(method) {
            SEARCH_TIMEOUT
        } else if loading {
            LOADING_REQUEST_TIMEOUT
        } else {
            REQUEST_TIMEOUT
        };
        if !self.answered.contains(method) {
            limit = limit.max(self.spec.first_answer_timeout);
        }
        let limit = (method != ExecuteCommand::METHOD).then_some(limit);
        self.record(&format!("Sent {method} ({id})"));
        self.pending.insert(
            RequestId::from(id),
            Pending::Request {
                question,
                asked: Instant::now(),
                limit,
                loading,
                reply,
            },
        );
        self.arm_deadline();
        Ok(RequestHandle {
            generation: self.generation,
            id,
        })
    }

    fn record(&mut self, text: &str) {
        if self.trace.len() == MAX_TRACE_LINES {
            self.trace.pop_front();
        }
        self.trace.push_back(short_text(text));
    }

    /// Sets the alarm for what is due next.
    fn arm_deadline(&self) {
        let pending = self.pending.values().filter_map(Pending::deadline);
        if let Some(next) = pending.chain(self.observer_wake).min() {
            (self.alarm).set(next.saturating_duration_since(Instant::now()));
        }
    }

    /// Gives outstanding interactive requests the loading budget.
    fn note_work(&mut self) {
        let now = Instant::now();
        for pending in self.pending.values_mut() {
            if let Pending::Request {
                question,
                asked,
                limit: Some(limit),
                loading,
                ..
            } = pending
                && question.method != DocumentDiagnosticRequest::METHOD
                && *asked + *limit > now
            {
                *loading = true;
                *limit = LOADING_REQUEST_TIMEOUT.max(*limit);
            }
        }
        self.arm_deadline();
    }

    fn close_overlay(&mut self) {
        let Some((request, uris)) = &self.overlay else {
            return;
        };
        if self.pending.contains_key(request) {
            return;
        }
        let closes = (uris.iter().cloned())
            .map(|uri| Outgoing::Close { uri })
            .collect();
        if self
            .connection()
            .is_none_or(|connection| connection.send(Outgoing::Batch(closes)) != Err(Refused::Full))
        {
            self.overlay = None;
        }
    }

    /// Drops an outstanding request before asking the server to cancel it.
    fn cancel(&mut self, id: &RequestId) {
        if self.pending.remove(id).is_none() {
            return;
        }
        self.send_cancel(id);
        self.close_overlay();
        self.arm_deadline();
    }

    fn send_cancel(&mut self, id: &RequestId) {
        self.record(&format!("Sent $/cancelRequest for {id}"));
        if let Some(connection) = self.connection() {
            let cancel = Notification::new(Cancel::METHOD.into(), serde_json::json!({ "id": id }));
            // A late response is ignored even if the full queue refuses cancellation.
            let _ = connection.send(Outgoing::Message(cancel.into()));
        }
    }

    /// A timeout marks analysis unhealthy while leaving the connection ready to retry.
    fn status(&self) -> ServerState {
        match (&self.state, &self.timeout) {
            (ServerState::Ready, Some((_, reason))) => ServerState::Failed(reason.clone()),
            (state, _) => state.clone(),
        }
    }

    fn analysis_issue(&self) -> Option<(bool, String)> {
        let status = self.analysis_status.as_ref()?;
        let (fatal, fallback) = match status.health {
            AnalysisHealth::Ok => return None,
            AnalysisHealth::Warning => (false, "analysis is partially available"),
            AnalysisHealth::Error => (true, "analysis is unavailable"),
        };
        let message = (status.message.clone())
            .unwrap_or_else(|| format!("{} {fallback}", self.spec.language_title));
        Some((fatal, message))
    }

    fn indexing(&self) -> bool {
        self.progress.is_active()
            || self
                .analysis_status
                .as_ref()
                .is_some_and(|status| !status.is_at_rest)
    }

    fn not_ready(&self) -> RequestError {
        match &self.state {
            ServerState::Starting => RequestError::Loading(self.spec.name.clone()),
            state => RequestError::NotReady {
                name: self.spec.name.clone(),
                state: format!("{state}. {RESTART_HINT}"),
            },
        }
    }

    fn label(&self) -> String {
        format!("{} for {}", self.spec.name, self.root.display())
    }
}

/// An open document and what its server has been told about it.
struct Tracked {
    path: PathBuf,
    dependency_root: Option<PathBuf>,
    /// The server that may handle it, if the folder of the file decides that.
    sought: Option<Rc<ServerSpec>>,
    /// Whether that folder was looked for at least once.
    is_placed: bool,
    candidate: Option<Candidate>,
    /// The name of its language. Empty if no server handles that.
    language: &'static str,
    /// The server that handles it; `None` if none does.
    server: Option<usize>,
    uri: Option<Uri>,
    /// The process that received the text, or 0 before any did.
    generation: u64,
    /// The number of the text that was sent last, or 0 before any was. It never
    /// gets smaller, and stays when the same text is opened again.
    version: i32,
    /// The session revision of the text that was sent.
    revision: u64,
    /// The text that was sent last.
    text: Rope,
    /// Whether the synchronized text differs from the file on disk.
    dirty: bool,
}

impl Tracked {
    /// What is registered for the server that may handle it.
    fn spec(&self) -> Option<&Rc<ServerSpec>> {
        (self.candidate.as_ref().map(|candidate| &candidate.spec)).or(self.sought.as_ref())
    }

    /// Whether it is still to be found out where the document belongs.
    fn is_pending(&self, roots: &Roots) -> bool {
        self.sought.is_some() && !self.is_placed
            || (self.candidate.as_ref()).is_some_and(|candidate| roots.is_pending(candidate))
    }

    /// Whether the document belongs to the root, as far as is known.
    fn may_belong(&self, roots: &Roots, root: &Path) -> bool {
        match (&self.candidate, &self.sought) {
            (Some(candidate), _) => roots.may_belong(candidate, root),
            (None, Some(spec)) => !self.is_placed && spec.resolves_workspaces(),
            (None, None) => false,
        }
    }
}

/// A workspace that changed: its root and the folders of its members.
type Changed = (PathBuf, BTreeSet<PathBuf>);

/// Whose folders a question is about.
struct Asked {
    documents: Vec<(DocumentId, PathBuf)>,
    /// Open projects, each with the name of a server that may handle it.
    projects: Vec<(PathBuf, String)>,
    /// What the servers hear of once the folders are known.
    changes: Vec<Changed>,
}

#[derive(Default)]
struct State {
    servers: Vec<Server>,
    documents: HashMap<DocumentId, Tracked>,
    roots: Roots,
    /// Whether to look for the folders of documents or projects.
    wants_folders: bool,
    /// The question for folders that is open. There is one at a time, so that its answer
    /// is the newest.
    finding: Option<Running>,
    /// Workspaces whose servers have not heard yet that they changed.
    changes: Vec<Changed>,
    open_projects: HashSet<PathBuf>,
    /// The names of the servers for open projects, as far as they are known.
    project_servers: HashMap<PathBuf, String>,
    /// The tab and path pairs retained when each project closed.
    closed_projects: HashMap<PathBuf, Vec<(DocumentId, PathBuf)>>,
    next_request: i32,
    next_generation: u64,
    closed: bool,
    retirement_queued: bool,
}

impl State {
    /// The server named by `key`, if it can be asked with `method` now.
    fn ready(&self, key: &ServerKey, method: &str) -> Result<usize, RequestError> {
        let found = self.servers.iter().position(|server| {
            !server.retiring && server.spec.name == key.name && server.root == key.root
        });
        let Some(index) = found else {
            // The one of an open project starts when it is wanted.
            return Err(if self.open_projects.contains(&key.root) {
                RequestError::Loading(key.name.clone())
            } else {
                RequestError::NotServed
            });
        };
        let server = &self.servers[index];
        if server.state != ServerState::Ready {
            return Err(server.not_ready());
        }
        server.check_method(method)?;
        Ok(index)
    }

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

    /// Asks a server to read its workspace again, if that is wanted and it is at
    /// rest. While it is still reading, a server may drop what it has yet to do for
    /// the request and miss parts of the workspace from then on. It says by its
    /// progress when it reads, so nothing waits for the answer. Returns whether
    /// it was asked.
    fn reload_at_rest(&mut self, index: usize, output: &OutputLog) -> bool {
        let server = &self.servers[index];
        let status = server.analysis_status.as_ref();
        let due = server.reload_wanted && status.is_some_and(|status| status.is_at_rest);
        let Some(method) = server.spec.reload_request.filter(|_| due) else {
            return false;
        };
        let id = next_request(self);
        let request = lsp_server::Request::new(id.into(), method.to_owned(), Value::Null);
        let server = &mut self.servers[index];
        let asked = server.send(Outgoing::Message(request.into()), output);
        if asked {
            server.reload_wanted = false;
            server.record(&format!("Sent {method} ({id})"));
        }
        asked
    }

    /// Closes the documents of a server and returns them, to be opened again. At the
    /// end of its indexing, a server may drop the search for problems that is under
    /// way, and not repeat that before the next edit, except for documents that are
    /// opened.
    fn close_documents(&mut self, index: usize, output: &OutputLog) -> Vec<DocumentId> {
        let generation = self.servers[index].generation;
        let open: Vec<_> = (self.documents.iter())
            .filter(|(_, tracked)| tracked.server == Some(index))
            .filter(|(_, tracked)| tracked.generation == generation)
            .map(|(id, _)| *id)
            .collect();
        for &id in &open {
            if close(self, id, output)
                && let Some(tracked) = self.documents.get_mut(&id)
            {
                tracked.generation = 0;
            }
        }
        open
    }

    fn retire_server(&mut self, index: usize, reason: &str) -> Vec<Finished> {
        let server = &mut self.servers[index];
        server.retiring = true;
        let replies = stop(server, reason);
        if !server.stopping {
            self.remove_server(index);
        }
        replies
    }

    /// Places the documents that were asked about, each with its path at that time and the
    /// folder that was found, and forgets what was known about workspaces that changed.
    fn place(
        &mut self,
        mut found: HashMap<DocumentId, (PathBuf, Option<PathBuf>)>,
        changes: &[Changed],
    ) {
        let mut outdated = HashSet::new();
        for (id, tracked) in &mut self.documents {
            let mut before = None;
            // It may have another name by now, and is asked about once more then.
            if let Some((path, folder)) = found.remove(id)
                && tracked.path == path
                && let Some(spec) = &tracked.sought
            {
                let candidate = folder.map(|folder| Candidate::new(Rc::clone(spec), folder));
                before = std::mem::replace(&mut tracked.candidate, candidate);
                tracked.is_placed = true;
            }
            let candidates = || before.iter().chain(&tracked.candidate);
            let has_changed = changes.iter().any(|(root, members)| {
                (tracked.server).is_some_and(|index| self.servers[index].root == *root)
                    || candidates().any(|candidate| {
                        members.contains(candidate.folder())
                            || self.roots.get(candidate) == Some(root)
                    })
                    || owning_project(&self.open_projects, &tracked.path) == Some(root)
                    || (members.iter())
                        .any(|member| !member.starts_with(root) && tracked.path.starts_with(member))
            });
            if has_changed {
                outdated.extend(candidates().map(|candidate| candidate.key.clone()));
            }
        }
        self.roots.refresh(|key| outdated.contains(key));
    }

    fn update_roots(&mut self, host: &Host, output: &OutputLog) {
        self.roots.update(
            self.documents
                .values()
                .filter_map(|tracked| tracked.candidate.as_ref()),
            host,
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
                    Some(tracked) => tracked.may_belong(&self.roots, root),
                    None => tab.provider.loaded().is_none(),
                }
            });
            !tabs.is_empty()
        });
    }
}

/// Has `reply` called for the module that asks now.
fn for_caller(
    reply: impl FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>) + 'static,
) -> Reply {
    let caller = Caller::now();
    Box::new(move |result, cx| {
        let _ = caller.call_with(cx, |cx| reply(result, cx));
    })
}

type OpenProjectNames = Rc<dyn Fn() -> Vec<(PathBuf, String)>>;

/// The language servers of the application, offered as a service.
///
/// Adapters register a [`ServerSpec`] with [`Self::register`]. When a
/// document with an editing session is open whose language a spec handles, the
/// server for the file's root folder is started, and the document's text is
/// sent to it whenever it changes: full text, with a version that grows with
/// every change. Read-only documents have no session and are not sent.
pub struct LanguageServers {
    specs: Registry<Rc<ServerSpec>>,
    languages: Rc<SourceLanguages>,
    project_names: Registry<OpenProjectNames>,
    /// The computer with the files of the projects.
    host: Host,
    inbox: Inbox,
    alarm: Rc<Alarm>,
    state: RefCell<State>,
}

impl LanguageServers {
    pub(crate) fn new(cx: &ActivationContext<'_>) -> Result<Self, ActivationError> {
        Ok(Self {
            specs: Registry::new(cx.module().clone()),
            languages: cx.require_service()?,
            project_names: Registry::new(cx.module().clone()),
            host: cx.host(),
            inbox: cx.inbox(),
            alarm: Rc::new(Alarm::new(cx.own_host(), |cx| {
                if let Some(servers) = cx.services.get::<LanguageServers>() {
                    servers.end_overdue(cx);
                }
            })),
            state: RefCell::default(),
        })
    }

    /// The computer with the files of the projects.
    pub(crate) fn host(&self) -> &Host {
        &self.host
    }

    /// Adds a server for documents that `spec` handles. The registering module
    /// must depend on this one; its spec is removed when it stops.
    pub fn register(
        &self,
        cx: &mut ActivationContext<'_>,
        mut spec: ServerSpec,
    ) -> Result<(), ActivationError> {
        // Servers run on when the adapter fails, so its functions are still asked.
        let adapter = Caller::now();
        let options = spec.initialization_options;
        let asked = adapter.clone();
        spec.initialization_options = Rc::new(move |root, process| {
            (asked.call(|| options(root, process))).unwrap_or_default()
        });
        let guarded = |process: ServerProcess| -> ServerProcess {
            let adapter = adapter.clone();
            Rc::new(move |folder| {
                (adapter.call(|| process(folder)))
                    .unwrap_or_else(|failure| Some(Err(failure.to_string())))
            })
        };
        spec.process = spec.process.map(guarded);
        spec.workspace_command = spec.workspace_command.map(guarded);
        spec.status = spec.status.map(|StatusNotification { method, read }| {
            let adapter = adapter.clone();
            let read = Rc::new(move |params| adapter.call(|| read(params)).ok().flatten());
            StatusNotification { method, read }
        });
        spec.formatting_hint = spec.formatting_hint.map(|hint| -> FormattingHint {
            let adapter = adapter.clone();
            Rc::new(move |answer| adapter.call(|| hint(answer)).ok().flatten())
        });
        spec.documented_item = spec.documented_item.map(|item| -> DocumentedItemOf {
            let adapter = adapter.clone();
            Rc::new(move |address| adapter.call(|| item(address)).ok().flatten())
        });
        let name = spec.name.clone();
        self.specs.register(cx, &name, Rc::new(spec))
    }

    fn specs(&self) -> impl Iterator<Item = Rc<ServerSpec>> + use<> {
        self.specs.values().into_iter().map(Contributed::into_data)
    }

    /// Registers project names and folders, with the active project first.
    pub fn register_project_names(
        &self,
        cx: &mut ActivationContext<'_>,
        names: impl Fn() -> Vec<(PathBuf, String)> + 'static,
    ) -> Result<(), ActivationError> {
        self.project_names.register(
            cx,
            &format!("project-names:{}", cx.module()),
            Rc::new(names),
        )
    }

    fn projects(&self) -> Vec<(PathBuf, String)> {
        self.project_names
            .values()
            .iter()
            .flat_map(|names| names.call(|list| list()).unwrap_or_default())
            .collect()
    }

    /// Shows the active analysis state first, followed by work in another
    /// project. The active project is named by the workspace status, so only
    /// other projects are named here.
    pub(crate) fn status_label(&self, shell: &Shell) -> Option<StatusLabel> {
        let projects = self.projects();
        let state = self.state.borrow();
        let tracked = (shell.active_document()).and_then(|tab| state.documents.get(&tab.id));
        let candidate = tracked.and_then(|tracked| tracked.candidate.as_ref());
        let failed = if let Some((root, _)) = projects.first() {
            state
                .roots
                .failures()
                .any(|(_, folder, _)| {
                    owning_project(&state.open_projects, folder) == Some(root.as_path())
                })
                .then(|| failed_label(None, PROJECT_HEALTH))
        } else {
            candidate
                .filter(|candidate| state.roots.failure(candidate).is_some())
                .map(|candidate| {
                    failed_label(Some(&folder_name(candidate.folder())), LANGUAGE_SERVERS)
                })
        };
        let active = active_server(&state, shell, &projects);
        let background = state.servers.iter().find(|server| {
            !server.retiring
                && active.is_none_or(|active| !std::ptr::eq(active, *server))
                && (server.state == ServerState::Starting || server.indexing())
        });
        let active_label = active.map(|server| Self::server_label(&projects, server));
        let pending = tracked.is_some_and(|tracked| {
            let folder = candidate.map_or(tracked.path.as_path(), Candidate::folder);
            tracked.is_pending(&state.roots)
                && projects.first().is_none_or(|(root, _)| {
                    owning_project(&state.open_projects, folder) == Some(root.as_path())
                })
        });
        let mut label = match (active_label, failed) {
            (Some(label), Some(failure)) => join(label, failure),
            (Some(label), None) => label,
            (None, Some(failure)) => failure,
            (None, None) => {
                let name = if projects.is_empty() {
                    candidate.map(|candidate| format!("{}: ", folder_name(candidate.folder())))
                } else {
                    Some(String::new())
                };
                if let Some(name) = name {
                    let of_document = tracked.and_then(Tracked::spec);
                    if pending {
                        let language = of_document
                            .map(|spec| format!("{} ", spec.language_title))
                            .unwrap_or_default();
                        let mut label =
                            StatusLabel::new(format!("{name}Discovering {language}workspace"));
                        label.progress = Some(StatusProgress::Unknown);
                        label
                    } else {
                        let of_project = (projects.first())
                            .and_then(|(root, _)| state.project_servers.get(root))
                            .and_then(|server| self.specs().find(|spec| spec.name == *server));
                        let analysis = (of_project.as_ref().or(of_document))
                            .map_or("Analysis".into(), |spec| {
                                format!("{} analysis", spec.language_title)
                            });
                        quiet(StatusLabel::new(format!("{name}{analysis} idle")))
                    }
                } else {
                    return background.map(|server| Self::server_label(&projects, server));
                }
            }
        };
        if let Some(server) = background {
            label = join(label, Self::server_label(&projects, server));
        }
        Some(label)
    }

    /// The analysis state of `server`, named after its project unless that
    /// is the active one.
    fn server_label(projects: &[(PathBuf, String)], server: &Server) -> StatusLabel {
        let project = project_name(projects, &server.root);
        let click = if project.is_some() {
            PROJECT_HEALTH
        } else {
            LANGUAGE_SERVERS
        };
        let mut details = Vec::new();
        let mut progress = None;
        let mut severity = None;
        let mut text = match server.status() {
            ServerState::Starting => {
                progress = Some(StatusProgress::Unknown);
                "Starting analysis…".into()
            }
            ServerState::Failed(error) => {
                details.push(error);
                let (state, level) = if server.state == ServerState::Ready {
                    // It runs, and may answer the next request.
                    ("Analysis not responding", Severity::Warning)
                } else {
                    ("Analysis unavailable", Severity::Error)
                };
                severity = Some(level);
                state.into()
            }
            ServerState::Ready => match server.progress.current() {
                Some((title, done, message)) => {
                    progress = Some(done.map_or(StatusProgress::Unknown, StatusProgress::Known));
                    details.extend(message.map(str::to_owned));
                    title
                }
                None if server.indexing() => {
                    progress = Some(StatusProgress::Unknown);
                    format!("Indexing {}", server.spec.language_title)
                }
                None => "Analysis ready".into(),
            },
        };
        if let Some((fatal, message)) = server.analysis_issue() {
            let (health, level) = if fatal {
                ("Analysis unavailable", Severity::Error)
            } else {
                ("Partial analysis", Severity::Warning)
            };
            severity.get_or_insert(level);
            details.insert(0, message);
            text = if server.indexing() {
                format!("{health} · {text}")
            } else {
                health.into()
            };
        } else if details.is_empty()
            && let Some(message) = server
                .analysis_status
                .as_ref()
                .and_then(|status| status.message.clone())
        {
            details.push(message);
        }
        if severity.is_some() {
            details.push(click.into());
        }
        let named = projects
            .first()
            .is_none_or(|(active, _)| *active != server.root);
        if named {
            let name = project.map_or_else(|| folder_name(&server.root), str::to_owned);
            text = format!("{name}: {text}");
        }
        let mut label = StatusLabel::new(text);
        label.detail = (!details.is_empty()).then(|| details.join("\n"));
        label.progress = progress;
        label.severity = severity;
        if label.progress.is_none() && label.severity.is_none() {
            label = quiet(label);
        }
        label
    }

    pub(crate) fn has_active_project(&self) -> bool {
        !self.projects().is_empty()
    }

    pub(crate) fn has_log(&self, shell: &Shell) -> bool {
        active_server(&self.state.borrow(), shell, &self.projects()).is_some()
    }

    pub(crate) fn log(&self, shell: &Shell) -> TextModel {
        let state = self.state.borrow();
        let projects = self.projects();
        let Some(server) = active_server(&state, shell, &projects) else {
            return TextModel {
                empty_hint: "Open a source file served by the active project to see its log."
                    .into(),
                ..TextModel::default()
            };
        };
        let lines = (server.stderr.iter())
            .map(|text| TextLine::new(format!("stderr: {text}"), Tone::Normal))
            .chain(
                (server.trace.iter())
                    .map(|text| TextLine::new(format!("trace: {text}"), Tone::Muted)),
            )
            .collect();
        let project = project_name(&projects, &server.root)
            .map_or_else(|| folder_name(&server.root), str::to_owned);
        let header = format!("{project} · {}", server.label());
        TextModel {
            lines,
            header: Some(TextLine::new(header, Tone::Normal)),
            ..TextModel::default()
        }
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
                state: match server.analysis_issue() {
                    Some((true, reason)) if server.state == ServerState::Ready => {
                        ServerState::Failed(reason)
                    }
                    _ => server.status(),
                },
                warning: server
                    .analysis_issue()
                    .and_then(|(fatal, reason)| (!fatal).then_some(reason)),
                documents: if server.stopping {
                    0
                } else {
                    documents(index, server.generation)
                },
                restarts: server.restarts,
            })
            .collect()
    }

    /// Gets the current analysis revision without starting a server.
    pub fn running_workspace_analysis(
        &self,
        name: &str,
        root: &Path,
    ) -> Result<WorkspaceAnalysis, RequestError> {
        let state = self.state.borrow();
        if state.closed || !state.open_projects.contains(root) {
            return Err(RequestError::NotServed);
        }
        state
            .servers
            .iter()
            .find(|server| server.spec.name == name && server.root == root && !server.retiring)
            .ok_or(RequestError::NotServed)?
            .workspace_analysis()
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
        self.request_with_loading(shell, document, method, params, move |result, cx| {
            reply(result.map(|answer| answer.value), cx);
        })
    }

    /// Requests information for command availability without changing interactive
    /// timeout status. A document observer can call this after synchronization.
    pub fn probe(
        &self,
        shell: &Shell,
        document: DocumentId,
        method: &str,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        reply: impl FnOnce(Result<Value, RequestError>, &mut CommandContext<'_>) + 'static,
    ) -> Result<RequestHandle, RequestError> {
        self.probe_synced(shell, document, method, params, move |result, cx| {
            reply(
                result.and_then(|answer| match answer.loading {
                    Some(name) => Err(RequestError::Loading(name)),
                    None => Ok(answer.value),
                }),
                cx,
            );
        })
    }

    /// Schedules a platform turn for document observers on the serving process's
    /// timer. The earliest wake wins. Observers can rearm later work on that turn.
    pub fn wake_observers_at(&self, document: DocumentId, deadline: Instant) {
        let mut state = self.state.borrow_mut();
        let Some(index) = state
            .documents
            .get(&document)
            .and_then(|tracked| tracked.server)
        else {
            return;
        };
        let server = &mut state.servers[index];
        if server.state == ServerState::Ready
            && !server.retiring
            && server.observer_wake.is_none_or(|when| deadline < when)
        {
            server.observer_wake = Some(deadline);
            server.arm_deadline();
        }
    }

    /// Identifies the ready server and analysis cycle for cached adapter
    /// results. While the server is loading, availability must be checked later.
    pub fn analysis_epoch(
        &self,
        document: DocumentId,
        method: &str,
    ) -> Result<(u64, u64), RequestError> {
        self.with_ready_analysis(document, method, |server| {
            (server.generation, server.analysis_cycle)
        })
    }

    /// Identifies the analysis and semantic refresh used for a token request.
    pub(crate) fn semantic_epoch(
        &self,
        document: DocumentId,
    ) -> Result<SemanticEpoch, RequestError> {
        self.with_ready_analysis(
            document,
            lsp_types::request::SemanticTokensFullRequest::METHOD,
            Server::semantic_epoch,
        )
    }

    fn with_ready_analysis<T>(
        &self,
        document: DocumentId,
        method: &str,
        inspect: impl FnOnce(&Server) -> T,
    ) -> Result<T, RequestError> {
        self.check(document, method)?;
        let state = self.state.borrow();
        let tracked = &state.documents[&document];
        let server = &state.servers[tracked.server.ok_or(RequestError::NotServed)?];
        if tracked.candidate.as_ref().is_none_or(|candidate| {
            state.roots.is_pending(candidate) || state.roots.get(candidate) != Some(&server.root)
        }) {
            return Err(unrouted(&state.roots, tracked));
        }
        if server.progress.is_active() {
            return Err(RequestError::Loading(server.spec.name.clone()));
        }
        Ok(inspect(server))
    }

    /// Supplies the negotiated token legend for the selected semantic epoch.
    pub(crate) fn semantic_format(
        &self,
        document: DocumentId,
        epoch: SemanticEpoch,
    ) -> Option<(Encoding, lsp_types::SemanticTokensLegend)> {
        let state = self.state.borrow();
        let tracked = state.documents.get(&document)?;
        let server = state.servers.get(tracked.server?)?;
        if server.semantic_epoch() != epoch {
            return None;
        }
        let options = crate::window::semantic::full_options(&server.capabilities)?;
        Some((server.encoding, options.legend.clone()))
    }

    /// The folder that decides which server analyses a document, such as that of its
    /// package. `None` until it was found.
    pub fn folder(&self, document: DocumentId) -> Option<PathBuf> {
        let state = self.state.borrow();
        let candidate = state.documents.get(&document)?.candidate.as_ref()?;
        Some(candidate.folder().to_owned())
    }

    /// Returns the URI and caret position in the serving client's encoding.
    pub fn document_position(
        &self,
        shell: &Shell,
        document: DocumentId,
    ) -> Option<(Uri, lsp_types::Position)> {
        let caret = session_of(shell, document)?.cursor();
        self.position_of(shell, document, caret)
    }

    /// Returns the URI and the position of `place` in the serving client's encoding.
    pub fn position_of(
        &self,
        shell: &Shell,
        document: DocumentId,
        place: TextPoint,
    ) -> Option<(Uri, lsp_types::Position)> {
        let session = session_of(shell, document)?;
        let state = self.state.borrow();
        let tracked = state.documents.get(&document)?;
        let server = state.servers.get(tracked.server?)?;
        Some((
            tracked.uri.clone()?,
            text::position(&session.text(), place, server.encoding),
        ))
    }

    /// Supplies loading context so the action can interpret its decoded result.
    pub(crate) fn request_with_loading(
        &self,
        shell: &Shell,
        document: DocumentId,
        method: &str,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        reply: impl FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>) + 'static,
    ) -> Result<RequestHandle, RequestError> {
        self.documents_changed(shell);
        self.request_synced(shell, document, method, params, reply)
    }

    /// Queues a request when the caller already synchronized documents to
    /// capture the text known to the server on this turn.
    pub(crate) fn request_synced(
        &self,
        shell: &Shell,
        document: DocumentId,
        method: &str,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        reply: impl FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>) + 'static,
    ) -> Result<RequestHandle, RequestError> {
        self.request_with_overlay(shell, (document, method), None, params, reply)
    }

    /// Discovers command availability without updating interactive timeout status.
    pub(crate) fn probe_synced(
        &self,
        shell: &Shell,
        document: DocumentId,
        method: &str,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        reply: impl FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>) + 'static,
    ) -> Result<RequestHandle, RequestError> {
        self.send_request(shell, (document, method), None, true, params, reply)
    }

    /// Opens exact closed-file contents before queuing a retry on the same server.
    pub(crate) fn request_with_overlay(
        &self,
        shell: &Shell,
        target: (DocumentId, &str),
        overlay: Option<Overlay>,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        reply: impl FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>) + 'static,
    ) -> Result<RequestHandle, RequestError> {
        self.send_request(shell, target, overlay, false, params, reply)
    }

    fn send_request(
        &self,
        shell: &Shell,
        (document, method): (DocumentId, &str),
        overlay: Option<Overlay>,
        background: bool,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        reply: impl FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>) + 'static,
    ) -> Result<RequestHandle, RequestError> {
        let session = session_of(shell, document).ok_or(RequestError::NotServed)?;
        let mut state = self.state.borrow_mut();
        let id = next_request(&mut state);
        let State {
            servers,
            documents,
            roots,
            ..
        } = &mut *state;
        let tracked = documents.get(&document).ok_or(RequestError::NotServed)?;
        if tracked.is_pending(roots) {
            return Err(unrouted(roots, tracked));
        }
        let (Some(index), Some(uri)) = (tracked.server, tracked.uri.clone()) else {
            return Err(unrouted(roots, tracked));
        };
        let server = &mut servers[index];
        if server.retiring
            || tracked.candidate.as_ref().is_none_or(|candidate| {
                candidate.spec.name != server.spec.name
                    || roots.get(candidate) != Some(&server.root)
            })
        {
            return Err(RequestError::NotServed);
        }
        if server.state == ServerState::Ready && !server.accepts.opens {
            return Err(RequestError::NotServed);
        }
        if server.state != ServerState::Ready {
            return Err(server.not_ready());
        }
        server.check_method(method)?;
        let revision = session.revision();
        if tracked.revision != revision && !server.accepts.changes {
            // The server only knows the text the document was opened with.
            return Err(RequestError::Outdated);
        }
        // The text did not fit in the queue.
        if tracked.generation != server.generation || tracked.revision != revision {
            return Err(RequestError::Busy(server.spec.name.clone()));
        }
        if method == lsp_types::request::Completion::METHOD {
            for (&id, buffer) in documents
                .iter()
                .filter(|(_, buffer)| buffer.server == Some(index))
            {
                if let Some(session) = session_of(shell, id)
                    && (buffer.generation != server.generation
                        || buffer.revision != session.revision())
                {
                    return Err(if server.accepts.changes {
                        RequestError::Busy(server.spec.name.clone())
                    } else {
                        RequestError::Outdated
                    });
                }
            }
        }
        let overlay = overlay.map(|(generation, files)| {
            let named = files.into_iter().map(|(path, text)| {
                let language = self.language_of(&path, &text);
                (path, language.unwrap_or(tracked.language), text)
            });
            (generation, named.collect())
        });
        let question = Question {
            document: Some((document, tracked.path.clone(), revision)),
            method: method.to_owned(),
            params: params(TextDocumentIdentifier { uri }),
            background,
        };
        server.ask(id, question, overlay, for_caller(reply), shell.output())
    }

    /// The server that analyses `document`, once its folder is known.
    pub(crate) fn server_of(&self, document: DocumentId) -> Option<ServerKey> {
        let state = self.state.borrow();
        let server = state.servers.get(state.documents.get(&document)?.server?)?;
        (!server.retiring).then(|| ServerKey {
            name: server.spec.name.clone(),
            root: server.root.clone(),
        })
    }

    /// The server for the code of the active project, if there is one. It need not run.
    pub(crate) fn server_of_project(&self) -> Option<ServerKey> {
        let (root, _) = self.projects().into_iter().next()?;
        let name = self.state.borrow().project_servers.get(&root)?.clone();
        Some(ServerKey { name, root })
    }

    /// Starts the server named by `key`, which a file of an open project would start too.
    pub(crate) fn start(&self, key: &ServerKey, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let spec = self.specs().find(|spec| spec.name == key.name);
        if let Some(spec) = spec
            && !state.closed
            && state.open_projects.contains(&key.root)
        {
            self.route(&mut state, spec, key.root.clone(), None, shell.output());
        }
    }

    /// The server named by `key`, if it can be asked with `method` now.
    /// [`RequestError::Loading`] also stands for one that has to be started.
    pub(crate) fn serving(&self, key: &ServerKey, method: &str) -> Result<Serving, RequestError> {
        let state = self.state.borrow();
        let server = &state.servers[state.ready(key, method)?];
        Ok(Serving {
            root: server.root.clone(),
            encoding: server.encoding,
            generation: server.generation,
            is_loading: server.indexing(),
            analysis_cycle: server.analysis_cycle,
            source_changes: server.source_changes,
        })
    }

    /// Sends `method`, which is about the whole workspace, to the server named by `key`.
    /// `reply` runs like that of [`Self::request`].
    pub(crate) fn request_workspace(
        &self,
        shell: &Shell,
        key: &ServerKey,
        method: &str,
        params: Value,
        reply: impl FnOnce(Result<Answered, RequestError>, &mut CommandContext<'_>) + 'static,
    ) -> Result<RequestHandle, RequestError> {
        let mut state = self.state.borrow_mut();
        let index = state.ready(key, method)?;
        let id = next_request(&mut state);
        let question = Question {
            document: None,
            method: method.to_owned(),
            params,
            background: false,
        };
        state.servers[index].ask(id, question, None, for_caller(reply), shell.output())
    }

    /// Why a request about `document` would be refused now. Busy servers
    /// and edits not yet sent are not judged.
    pub(crate) fn check(&self, document: DocumentId, method: &str) -> Result<(), RequestError> {
        let state = self.state.borrow();
        let tracked = state
            .documents
            .get(&document)
            .ok_or(RequestError::NotServed)?;
        let server = tracked
            .server
            .and_then(|index| state.servers.get(index))
            .filter(|server| !server.retiring)
            .ok_or_else(|| unrouted(&state.roots, tracked))?;
        match server.state {
            ServerState::Ready if server.accepts.opens => server.check_method(method),
            ServerState::Ready => Err(RequestError::NotServed),
            _ => Err(server.not_ready()),
        }
    }

    /// Distinguishes explicit source-action kinds from a generic provider.
    pub(crate) fn organize_imports(&self, document: DocumentId) -> OrganizeImports {
        use lsp_types::CodeActionProviderCapability::{Options, Simple};

        let state = self.state.borrow();
        let Some(server) = state
            .documents
            .get(&document)
            .and_then(|tracked| state.servers.get(tracked.server?))
            .filter(|server| {
                server.state == ServerState::Ready && server.accepts.opens && !server.retiring
            })
        else {
            return OrganizeImports::Unsupported;
        };
        let unspecified = || OrganizeImports::Unspecified {
            generation: server.generation,
            analysis_cycle: server.analysis_cycle,
            loading: server.progress.is_active(),
        };
        match &server.capabilities.code_action_provider {
            Some(Options(options))
                if options.code_action_kinds.as_ref().is_some_and(|kinds| {
                    kinds
                        .iter()
                        .any(|kind| crate::window::assist::is_organize_imports(kind.as_str()))
                }) =>
            {
                OrganizeImports::Supported
            }
            Some(Simple(true)) => unspecified(),
            Some(Options(options)) if options.code_action_kinds.is_none() => unspecified(),
            _ => OrganizeImports::Unsupported,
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

    /// Whether the process `generation` has the current text of `document`, which is
    /// open with `revision`.
    pub(crate) fn has_text(&self, generation: u64, document: DocumentId, revision: u64) -> bool {
        let state = self.state.borrow();
        (state.documents.get(&document))
            .is_some_and(|sent| sent.generation == generation && sent.revision == revision)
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

    /// What the server of `document` does for a code action that the user has chosen.
    pub(crate) fn abilities(&self, document: DocumentId) -> Abilities {
        let state = self.state.borrow();
        let Some(server) =
            (state.documents.get(&document)).and_then(|tracked| state.servers.get(tracked.server?))
        else {
            return Abilities::default();
        };
        let commands = &server.capabilities.execute_command_provider;
        Abilities {
            resolves: server
                .check_method(CodeActionResolveRequest::METHOD)
                .is_ok(),
            commands: (commands.as_ref())
                .map(|provider| provider.commands.clone())
                .unwrap_or_default(),
        }
    }

    /// Answers the request `id` of the process `generation`, if that still runs.
    pub(crate) fn answer(&self, generation: u64, id: RequestId, answer: impl serde::Serialize) {
        let state = self.state.borrow();
        let server = (state.servers.iter()).find(|server| server.generation == generation);
        if let Some(connection) = server.and_then(Server::connection) {
            let response = Response::new_ok(id, answer);
            let _ = connection.send(Outgoing::Message(response.into()));
        }
    }

    /// The folder the server of `document` analyses.
    pub(crate) fn root(&self, document: DocumentId) -> Option<PathBuf> {
        let state = self.state.borrow();
        let tracked = state.documents.get(&document)?;
        Some(state.servers.get(tracked.server?)?.root.clone())
    }

    /// An open document of the server that analyses the file or folder `path`,
    /// for a request with this method. The file need not be open.
    pub(crate) fn document_near(&self, path: &Path, method: &str) -> Result<DocumentId, String> {
        let state = self.state.borrow();
        let served = (state.documents.iter())
            .filter_map(|(id, tracked)| Some((*id, &state.servers.get(tracked.server?)?.root)));
        let (document, _) = served
            .filter(|(_, root)| path.starts_with(root))
            .max_by_key(|(_, root)| root.as_os_str().len())
            .ok_or("no source file of its project is open")?;
        self.check(document, method)
            .map_err(|error| error.to_string())?;
        Ok(document)
    }

    /// The ready process currently serving this document, if any.
    pub(crate) fn generation(&self, document: DocumentId) -> Option<u64> {
        let state = self.state.borrow();
        let tracked = state.documents.get(&document)?;
        let server = state.servers.get(tracked.server?)?;
        (server.state == ServerState::Ready && !server.retiring).then_some(server.generation)
    }

    /// How the server of `document` counts columns.
    pub fn encoding(&self, document: DocumentId) -> Encoding {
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
        server.cancel(&RequestId::from(request.id));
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
            if only.is_none() {
                state.roots.retry(None);
                state.update_roots(&self.host, cx.shell.output());
            }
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
                if state.servers[index].standalone.is_some()
                    && !state.open_projects.contains(&state.servers[index].root)
                {
                    let keys: HashSet<_> = state
                        .documents
                        .values()
                        .filter(|document| document.server == Some(index))
                        .filter_map(|document| Some(document.candidate.as_ref()?.key.clone()))
                        .collect();
                    if !keys.is_empty() {
                        state.roots.refresh(|key| keys.contains(key));
                        let server = &mut state.servers[index];
                        server.awaiting_lookup = true;
                        server.restarts += 1;
                        server.state = ServerState::Starting;
                        restarted.push(label);
                        continue;
                    }
                }
                restart(&mut state, index, &self.host, cx.shell.output());
                restarted.push(label);
            }
            state.update_roots(&self.host, cx.shell.output());
        }
        cx.shell.set_status(match (only, restarted.as_slice()) {
            (Some(_), [label]) => format!("Restarting {label}"),
            _ => "Restarting language servers".into(),
        });
        finish(replies, cx);
    }

    /// Reloads analysis for this workspace, once it is known where the documents belong now.
    /// A server that can be asked to keeps what it knows meanwhile, and is asked once it is
    /// at rest. Another one is replaced, and the new one gets the current text of the open
    /// documents, including unsaved edits.
    pub fn refresh_workspace(&self, root: &Path, members: &BTreeSet<PathBuf>) {
        let mut state = self.state.borrow_mut();
        state.changes.retain(|(changed, _)| changed != root);
        state.changes.push((root.to_owned(), members.clone()));
        state.wants_folders = true;
        self.find_folders(&mut state);
    }

    /// Asks where documents belong that are new, and all of them when a workspace changed.
    fn find_folders(&self, state: &mut State) {
        if state.closed || state.finding.is_some() || !std::mem::take(&mut state.wants_folders) {
            return;
        }
        let changes = std::mem::take(&mut state.changes);
        let mut files = Vec::new();
        let mut documents = Vec::new();
        for (id, tracked) in &state.documents {
            if let Some(spec) = &tracked.sought
                && (!tracked.is_placed || !changes.is_empty())
            {
                files.push((spec.name.clone(), RawPath::from(tracked.path.as_path())));
                documents.push((*id, tracked.path.clone()));
            }
        }
        let mut projects = Vec::new();
        for root in &state.open_projects {
            for spec in self.specs() {
                // What lies beside the manifest belongs to the project. It need not be there.
                files.push((spec.name.clone(), RawPath::from(root.join("file"))));
                projects.push((root.clone(), spec.name.clone()));
            }
        }
        let asked = Asked {
            documents,
            projects,
            changes,
        };
        state.finding = Some(self.host.ask(FindFolders(files), move |found, cx| {
            if let Some(servers) = cx.services.get::<LanguageServers>() {
                servers.folders_found(asked, found, cx);
            }
        }));
    }

    /// Notes where documents and projects belong, and lets the servers of the workspaces
    /// that changed read them again.
    fn folders_found(
        &self,
        asked: Asked,
        found: Result<Vec<Option<RawPath>>, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let mut replies = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            state.finding = None;
            let output = cx.shell.output();
            let mut folders = found
                .unwrap_or_else(|reason| {
                    let problem = format!("Cannot find the folders of source files: {reason}");
                    output.append(problem, Tone::Error);
                    vec![None; asked.documents.len() + asked.projects.len()]
                })
                .into_iter()
                .map(|folder| folder.map(PathBuf::from));
            let documents: HashMap<_, _> = (asked.documents.into_iter())
                .zip(&mut folders)
                .map(|((id, path), folder)| (id, (path, folder)))
                .collect();
            state.project_servers = (asked.projects.into_iter())
                .zip(folders)
                .filter_map(|((root, server), folder)| {
                    (folder.as_ref() == Some(&root)).then_some((root, server))
                })
                .collect();
            state.place(documents, &asked.changes);
            state.update_roots(&self.host, output);
            for (root, _) in &asked.changes {
                replies.extend(self.reload(&mut state, root, cx.shell));
            }
            // Something may have changed since the question.
            self.find_folders(&mut state);
        }
        finish(replies, cx);
    }

    /// Lets the servers of a workspace read it again.
    fn reload(&self, state: &mut State, root: &Path, shell: &mut Shell) -> Vec<Finished> {
        let mut replies = Vec::new();
        for index in 0..state.servers.len() {
            let server = &state.servers[index];
            if server.retiring || server.root != root {
                continue;
            }
            let label = server.label();
            if server.can_reload() {
                state.servers[index].reload_wanted = true;
                state.reload_at_rest(index, shell.output());
            } else {
                replies.extend(stop(
                    &mut state.servers[index],
                    &format!("{label} workspace changed"),
                ));
                restart(state, index, &self.host, shell.output());
                state.servers[index].refreshing =
                    !matches!(state.servers[index].state, ServerState::Failed(_));
            }
            shell
                .trace_mut()
                .record("language-server.workspace-refreshed", label);
        }
        replies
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
                            Some(tracked) => tracked.may_belong(&state.roots, root),
                            None => (file_session(tab))
                                .and_then(|session| self.spec_of(&session))
                                .is_some_and(|(spec, _)| spec.resolves_workspaces()),
                        };
                        workspace.then(|| (tab.id, path.to_owned()))
                    })
                    .collect();
                state.closed_projects.insert(root.clone(), retained);
            }
            let mut changed = HashSet::new();
            for tracked in state.documents.values_mut() {
                if let Some(candidate) = &mut tracked.candidate {
                    let command = candidate
                        .spec
                        .workspace_command
                        .as_ref()
                        .and_then(|choose| choose(candidate.folder()));
                    if candidate.command != command {
                        changed.insert(candidate.key.clone());
                        candidate.command = command;
                    }
                }
            }
            state.roots.refresh(|key| changed.contains(key));
            state.update_roots(&self.host, cx.shell.output());
            let State {
                open_projects,
                closed_projects,
                project_servers,
                ..
            } = &mut *state;
            closed_projects.retain(|root, _| !open_projects.contains(root));
            project_servers.retain(|root, _| open_projects.contains(root));
            state.wants_folders = true;
            self.find_folders(&mut state);
            for index in (0..state.servers.len()).rev() {
                let server = &state.servers[index];
                if !server.spec.resolves_workspaces() {
                    continue;
                }
                if closed.contains(&server.root) {
                    let reason = format!("{} stopped because its project closed", server.label());
                    cx.shell
                        .trace_mut()
                        .record("language-server.project-closed", server.label());
                    replies.extend(state.retire_server(index, &reason));
                }
            }
        }
        finish(replies, cx);
        self.reconfigure(cx);
    }

    /// Retires analyzers left unused by a route change. Recheck ownership
    /// after the observer turn, which may have assigned another document.
    fn retire_unused(&self, cx: &mut CommandContext<'_>) {
        let mut replies = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            state.retirement_queued = false;
            for index in (0..state.servers.len()).rev() {
                let server = &mut state.servers[index];
                if !std::mem::take(&mut server.retire_if_unused) || server.retiring {
                    continue;
                }
                let root = &state.servers[index].root;
                if state.open_projects.contains(root)
                    || state
                        .documents
                        .values()
                        .any(|tracked| tracked.server == Some(index))
                {
                    continue;
                }
                let reason = format!(
                    "{} stopped because its documents changed workspace",
                    state.servers[index].label()
                );
                replies.extend(state.retire_server(index, &reason));
            }
        }
        finish(replies, cx);
    }

    /// Restarts servers whose launch or initialization options have changed.
    /// A replacement receives the current text of open documents, including unsaved edits.
    pub fn reconfigure(&self, cx: &mut CommandContext<'_>) {
        let mut replies = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            if state.closed {
                return;
            }
            for index in 0..state.servers.len() {
                let server = &state.servers[index];
                if server.retiring || server.stopping && server.state == ServerState::Starting {
                    continue;
                }
                if server.is_current() {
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
                restart(&mut state, index, &self.host, cx.shell.output());
            }
        }
        finish(replies, cx);
    }

    /// Failed workspace lookups belonging to this open project. A nested
    /// project owns the candidates under it.
    pub fn workspace_failures(&self, root: &Path) -> Vec<WorkspaceFailure> {
        let state = self.state.borrow();
        state
            .roots
            .failures()
            .filter(|(_, folder, _)| owning_project(&state.open_projects, folder) == Some(root))
            .map(|(name, folder, reason)| WorkspaceFailure {
                name: name.to_owned(),
                folder: folder.to_owned(),
                reason: format!("Cannot locate the workspace: {reason}"),
            })
            .collect()
    }

    pub(crate) fn has_failed_lookup(&self, name: &str, folder: &Path) -> bool {
        self.state
            .borrow()
            .roots
            .failures()
            .any(|(server, candidate, _)| server == name && candidate == folder)
    }

    pub(crate) fn retry_lookup(&self, name: &str, folder: &Path, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        state.roots.retry(Some((name, folder)));
        state.update_roots(&self.host, cx.shell.output());
        cx.shell.set_status(format!(
            "Retrying workspace lookup for {}",
            folder.display()
        ));
    }

    /// Whether a server or a failed lookup is available to restart.
    pub(crate) fn any(&self) -> bool {
        let state = self.state.borrow();
        state.servers.iter().any(|server| !server.retiring)
            || state.roots.failures().next().is_some()
    }

    /// Installs a lookup result and lets the next document sync route it.
    pub(crate) fn root_resolved(
        &self,
        result: Result<crate::ResolvedWorkspace, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let mut state = self.state.borrow_mut();
        if !state.closed {
            state.roots.complete(result, cx);
            state.update_roots(&self.host, cx.shell.output());
        }
    }

    /// Goes on after the end of the process with `generation`.
    fn ended(&self, generation: u64, ended: Ended, cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let Some(index) = (state.servers.iter()).position(|server| server.generation == generation)
        else {
            return;
        };
        let output = cx.shell.output();
        let server = &mut state.servers[index];
        server.connection = None;
        let was_expected = std::mem::take(&mut server.stopping);
        let replies = match ended {
            _ if was_expected && server.retiring => {
                // The document observer can route files for this root
                // again once the old process no longer owns the slot.
                state.remove_server(index);
                Vec::new()
            }
            ended if was_expected => {
                let reason = match ended {
                    Ended::NotStarted(reason) => reason,
                    Ended::Exited { reason, stderr } => {
                        server.stderr = stderr;
                        reason
                    }
                };
                server.record(&format!("Process stopped: {reason}"));
                if server.state == ServerState::Starting && !server.awaiting_lookup {
                    start(&mut state, index, &self.host, output);
                }
                Vec::new()
            }
            Ended::NotStarted(error) => {
                let reason = format!("cannot be started: {error}. {}", server.spec.install_hint);
                fail(server, reason.trim_end(), output)
            }
            Ended::Exited { reason, stderr } => {
                crashed(&mut state, index, &reason, stderr, &self.host, output)
            }
        };
        drop(state);
        finish(replies, cx);
    }

    /// Gives up what has taken too long, and sets the alarm for the rest.
    fn end_overdue(&self, cx: &mut CommandContext<'_>) {
        let mut replies = Vec::new();
        let now = Instant::now();
        for server in &mut self.state.borrow_mut().servers {
            let is_late = (server.pending.values())
                .any(|pending| matches!(pending, Pending::Initialize { until } if *until <= now));
            replies.extend(if is_late {
                let limit = server.spec.start_timeout;
                let reason = format!("did not finish starting within {limit:?}");
                fail(server, &reason, cx.shell.output())
            } else {
                request_deadline(server, cx.shell)
            });
        }
        finish(replies, cx);
    }

    /// Applies what the process with `generation` tells. An earlier process of a
    /// restarted server is ignored. Events arrive in the
    /// background and update analysis status independently of the user's
    /// transient messages. Replies can also report the result of an action.
    fn handle(&self, generation: u64, told: Told<Event, Ended>, cx: &mut CommandContext<'_>) {
        let event = match told {
            Told::Event(event) => event,
            Told::Ended(ended) => return self.ended(generation, ended, cx),
        };
        let mut replies = Vec::new();
        let mut came_to_rest = false;
        {
            let mut state = self.state.borrow_mut();
            let Some(index) =
                (state.servers.iter()).position(|server| server.generation == generation)
            else {
                return;
            };
            let output = cx.shell.output();
            let server = &mut state.servers[index];
            if server.stopping {
                return;
            }
            match event {
                Event::Response(response)
                    if (server.pending.get(&response.id)).is_some_and(|pending| {
                        matches!(pending, Pending::Request { .. })
                            && pending
                                .deadline()
                                .is_some_and(|when| when <= Instant::now())
                    }) =>
                {
                    replies = request_deadline(server, cx.shell);
                }
                Event::Response(response) => {
                    server.record(&format!("Received response ({})", response.id));
                    if let Some(reply) = answer(server, response, cx.shell, output) {
                        drop(state);
                        let (reply, result) = reply;
                        reply(result, cx);
                        return;
                    }
                }
                Event::Message { error, text } => {
                    server.record(&text);
                    output.append(
                        format!("{}: {text}", server.spec.name),
                        if error { Tone::Error } else { Tone::Warning },
                    );
                }
                Event::Progress(params) => {
                    let lsp_types::ProgressParamsValue::WorkDone(progress) = &params.value;
                    let transition = !matches!(progress, lsp_types::WorkDoneProgress::Report(_));
                    let was_active = server.progress.is_active();
                    let text = server.progress.update(params);
                    let active = server.progress.is_active();
                    // The observer may see begin and end in one turn.
                    if active && !was_active {
                        server.analysis_cycle += 1;
                    }
                    server.record(&text);
                    if transition {
                        cx.shell.trace_mut().record(
                            "language-server.progress",
                            format!("{}: {text}", server.label()),
                        );
                    }
                    if server.state == ServerState::Ready && active {
                        server.note_work();
                    }
                }
                Event::Status(params) => {
                    let read = server.spec.status.as_ref().map(|status| &status.read);
                    let Some(mut status) = read.and_then(|read| read(params)) else {
                        return;
                    };
                    status.message = status.message.as_deref().map(short_text);
                    server.record(&format!(
                        "Analysis health: {:?}, at rest: {}",
                        status.health, status.is_at_rest
                    ));
                    let is_at_rest = status.is_at_rest;
                    let before = server.analysis_status.replace(status);
                    came_to_rest = is_at_rest && !before.is_some_and(|before| before.is_at_rest);
                }
                Event::ApplyEdit(request) => {
                    server.record("The server asks for a change of files");
                    drop(state);
                    if let Some(assist) = cx.services.get::<Assist>() {
                        assist.server_edit(generation, request, cx);
                    }
                    return;
                }
                Event::SemanticRefresh => server.semantic_refreshes += 1,
                Event::Trace(text) => server.record(&text),
                Event::Diagnostics(params) => {
                    if let Some(document) = publish(&state, index, params, cx.shell) {
                        drop(state);
                        self.pull(cx.shell, document);
                        return;
                    }
                }
                Event::Errors(lines) => {
                    server.stderr.extend(lines);
                    let surplus = server.stderr.len().saturating_sub(STDERR_TAIL_LINES);
                    server.stderr.drain(..surplus);
                }
                Event::Written => {
                    if let Some(connection) = &server.connection {
                        connection.note_written();
                    }
                    server.close_overlay();
                }
            }
            let output = cx.shell.output();
            if !state.reload_at_rest(index, output) && came_to_rest {
                // They open at once: a request that is sent once more is about their text.
                for id in state.close_documents(index, output) {
                    if let Some(session) = session_of(cx.shell, id) {
                        self.sync(&mut state, id, &session, output);
                    }
                }
            }
        }
        finish(replies, cx);
    }
}

/// A project selection takes priority over a tab left open from another project.
fn active_server<'a>(
    state: &'a State,
    shell: &Shell,
    projects: &[(PathBuf, String)],
) -> Option<&'a Server> {
    let document = shell
        .active_document()
        .and_then(|tab| state.documents.get(&tab.id))
        .and_then(|tracked| state.servers.get(tracked.server?));
    if let Some((root, _)) = projects.first() {
        return document
            .filter(|server| !server.retiring && server.root == *root)
            .or_else(|| {
                state
                    .servers
                    .iter()
                    .find(|server| !server.retiring && server.root == *root)
            });
    }
    document.filter(|server| !server.retiring)
}

fn unrouted(roots: &Roots, tracked: &Tracked) -> RequestError {
    if let Some(spec) = tracked.sought.as_ref().filter(|_| !tracked.is_placed) {
        return RequestError::Loading(spec.name.clone());
    }
    let Some(candidate) = &tracked.candidate else {
        return RequestError::NotServed;
    };
    if let Some(reason) = roots.failure(candidate) {
        return RequestError::NotReady {
            name: candidate.spec.name.clone(),
            state: format!("cannot locate the workspace: {reason}. {RESTART_HINT}"),
        };
    }
    if roots.is_pending(candidate) {
        return RequestError::Loading(candidate.spec.name.clone());
    }
    RequestError::NotServed
}

fn owning_project<'a>(projects: &'a HashSet<PathBuf>, folder: &Path) -> Option<&'a Path> {
    projects
        .iter()
        .map(PathBuf::as_path)
        .filter(|root| folder.starts_with(root))
        .max_by_key(|root| root.as_os_str().len())
}

fn project_name<'a>(projects: &'a [(PathBuf, String)], root: &Path) -> Option<&'a str> {
    projects
        .iter()
        .find(|(candidate, _)| candidate == root)
        .map(|(_, name)| name.as_str())
}

/// What a click on a failed analysis label opens, for its detail.
const PROJECT_HEALTH: &str = "Click to open Project Health.";
const LANGUAGE_SERVERS: &str = "Click to open Language Servers.";

/// The label for a workspace whose analysis cannot start, named after
/// `folder` when it belongs to no open project.
fn failed_label(folder: Option<&str>, click: &str) -> StatusLabel {
    let text = match folder {
        Some(folder) => format!("{folder}: Analysis unavailable"),
        None => "Analysis unavailable".into(),
    };
    let mut label = StatusLabel::new(text);
    label.detail = Some(click.into());
    label.severity = Some(Severity::Error);
    label
}

/// Shows a label that needs no attention as an icon.
fn quiet(mut label: StatusLabel) -> StatusLabel {
    label.parts = vec![StatusPart::icon("zap", "", Tone::Muted)];
    label
}

/// Puts `second` after `first` in one label, keeping both details and the
/// more serious severity. A label has one indicator: the first's progress,
/// else the second's.
fn join(mut first: StatusLabel, second: StatusLabel) -> StatusLabel {
    if !(first.parts.is_empty() && second.parts.is_empty()) {
        if first.parts.is_empty() {
            first.parts.push(StatusPart::text(&first.text));
        }
        if second.parts.is_empty() {
            first.parts.push(StatusPart::text(&second.text));
        } else {
            first.parts.extend(second.parts);
        }
    }
    first.text = format!("{} | {}", first.text, second.text);
    let details = [first.detail.take(), second.detail].into_iter().flatten();
    first.detail = Some(details.collect::<Vec<_>>().join("\n")).filter(|detail| !detail.is_empty());
    first.progress = first.progress.or(second.progress);
    if let Some(severity) = second.severity {
        first.mark(severity);
    }
    first
}

fn folder_name(root: &Path) -> String {
    root.file_name().map_or_else(
        || root.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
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
            let Some(session) = file_session(document) else {
                continue;
            };
            open.insert(document.id);
            changed |= self.track(&mut state, document.id, &session, shell);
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
            state.update_roots(&self.host, shell.output());
        }
        self.find_folders(&mut state);
        state.forget_unused_closed_projects(shell);
        for document in shell.documents() {
            if let Some(session) = file_session(document) {
                self.sync(&mut state, document.id, &session, shell.output());
            }
        }
        // Deliver pending replies with a command context, outside the observer
        // and its state borrow. A full inbox will trigger another observer turn.
        if !state.retirement_queued && state.servers.iter().any(|server| server.retire_if_unused) {
            state.retirement_queued = self
                .inbox
                .try_post(Box::new(|cx| {
                    if let Some(servers) = cx.services.get::<LanguageServers>() {
                        servers.retire_unused(cx);
                    }
                }))
                .is_ok();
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
        shell: &Shell,
    ) -> bool {
        let path = session.path();
        let output = shell.output();
        let dependency_root = shell.dependency_workspace(&path).map(Path::to_owned);
        if state.documents.get(&id).is_some_and(|tracked| {
            tracked.path == path && tracked.dependency_root == dependency_root
        }) || !close(state, id, output)
        {
            return false;
        }
        // A document saved under a new name keeps counting versions.
        let version = state
            .documents
            .get(&id)
            .map_or(0, |tracked| tracked.version);
        clear_diagnostics(session);
        let (spec, language) = self.spec_of(session).unzip();
        let candidate = (dependency_root.clone().zip(spec.clone()))
            .map(|(root, spec)| Candidate::new(spec, root));
        let sought = spec.filter(|_| dependency_root.is_none() && !session.is_read_only());
        state.wants_folders |= sought.is_some();
        let uri = file_uri(&path);
        state.documents.insert(
            id,
            Tracked {
                path,
                dependency_root,
                sought,
                is_placed: false,
                candidate,
                language: language.unwrap_or_default(),
                server: None,
                uri,
                generation: 0,
                version,
                revision: 0,
                text: Rope::new(),
                dirty: false,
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
        if tracked.is_pending(&state.roots) {
            return;
        }
        let route = tracked.candidate.as_ref().and_then(|candidate| {
            let root = state.roots.get(candidate)?;
            (tracked.uri.is_some()
                && (!candidate.spec.resolves_workspaces()
                    || !state.closed_projects.contains_key(root)))
            .then_some((&candidate.spec, root, state.roots.process(candidate)))
        });
        let same = tracked.server.is_some_and(|index| {
            let server = &state.servers[index];
            route.is_some_and(|(spec, root, _)| {
                server.spec.name == spec.name && &server.root == root
            })
        });
        if !same {
            let route = route
                .map(|(spec, root, process)| (Rc::clone(spec), root.clone(), process.cloned()));
            if let Some(previous) = tracked.server {
                if !close(state, id, output) {
                    return;
                }
                clear_diagnostics(session);
                state.servers[previous].retire_if_unused = true;
            }
            let index = route
                .and_then(|(spec, root, process)| self.route(state, spec, root, process, output));
            let tracked = state.documents.get_mut(&id).expect("tracked above");
            tracked.server = index;
            tracked.generation = 0;
        } else if let Some(index) = tracked.server
            && state.servers[index].awaiting_lookup
        {
            let updated = route.and_then(|(_, _, process)| process).cloned();
            let server = &mut state.servers[index];
            server.standalone = updated;
            server.awaiting_lookup = false;
            if !server.stopping {
                start(state, index, &self.host, output);
            }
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
        if !server.refreshing
            && (server.stopping
                || server.state != ServerState::Ready
                || tracked.generation != server.generation)
        {
            clear_diagnostics(session);
        }
        if server.stopping
            || server.state != ServerState::Ready
            || !server.accepts.opens
            || server
                .overlay
                .as_ref()
                .is_some_and(|(_, files)| files.contains(&uri))
        {
            return;
        }
        let revision = session.revision();
        // A server can get the same text once more while it answers a question.
        // With the same number, the answer still fits.
        let same = tracked.version > 0 && tracked.revision == revision;
        let version = tracked.version + i32::from(!same);
        let opened = tracked.generation != server.generation;
        let dirty = session.status().dirty;
        let text = session.text();
        let message = if opened {
            Outgoing::Open {
                uri,
                language: tracked.language.to_owned(),
                version,
                text: EditorText(text.clone()),
            }
        } else if tracked.revision != revision && server.accepts.changes {
            Outgoing::Change {
                uri,
                version,
                change: TextChange::between(&tracked.text, &text),
            }
        } else {
            if tracked.revision == revision && tracked.dirty != dirty {
                tracked.dirty = dirty;
                server.source_changes += 1;
            }
            return;
        };
        if server.send(message, output) {
            tracked.version = version;
            tracked.generation = server.generation;
            tracked.revision = revision;
            tracked.text = text;
            tracked.dirty = dirty;
            if !opened || dirty {
                server.source_changes += 1;
            }
        }
    }

    /// The name of the language of a file with this text.
    fn language_of(&self, path: &Path, text: &Rope) -> Option<&'static str> {
        // Only the first line counts, which can be the whole of a large file.
        let start: String = text.chars().take(MAX_FIRST_LINE).collect();
        Some(self.languages.for_file(path, &start)?.name)
    }

    /// The server for a file with this text, and the name of its language.
    pub(crate) fn spec_for(
        &self,
        path: &Path,
        text: &Rope,
    ) -> Option<(Rc<ServerSpec>, &'static str)> {
        let language = self.language_of(path, text)?;
        let spec = (self.specs()).find(|spec| spec.languages.iter().any(|it| it == language))?;
        Some((spec, language))
    }

    /// The same for the file of a document.
    pub(crate) fn spec_of(
        &self,
        session: &DocumentSession,
    ) -> Option<(Rc<ServerSpec>, &'static str)> {
        self.spec_for(&session.path(), &session.text())
    }

    /// The same for the document with this id, while it is open.
    pub(crate) fn spec_of_document(
        &self,
        shell: &Shell,
        document: DocumentId,
    ) -> Option<(Rc<ServerSpec>, &'static str)> {
        self.spec_of(&session_of(shell, document)?)
    }

    /// Reuses or starts the server for this adapter and resolved root.
    /// Returns none while a closed project's process is still being reaped.
    fn route(
        &self,
        state: &mut State,
        spec: Rc<ServerSpec>,
        root: PathBuf,
        standalone: Option<Result<ProcessSpec, String>>,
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
            standalone,
            awaiting_lookup: false,
            launch: None,
            generation: 0,
            state: ServerState::Starting,
            connection: None,
            stopping: false,
            retiring: false,
            retire_if_unused: false,
            refreshing: false,
            pending: HashMap::new(),
            answered: HashSet::new(),
            alarm: Rc::clone(&self.alarm),
            observer_wake: None,
            overlay: None,
            timeout: None,
            progress: Progress::default(),
            analysis_status: None,
            reload_wanted: false,
            analysis_cycle: 0,
            semantic_refreshes: 0,
            source_changes: 0,
            trace: VecDeque::new(),
            stderr: Vec::new(),
            accepts: Accepts::default(),
            capabilities: Default::default(),
            encoding: Encoding::default(),
            restarts: 0,
            crashes: Vec::new(),
            jam_reported: false,
        });
        let index = state.servers.len() - 1;
        start(state, index, &self.host, output);
        Some(index)
    }
}

impl ModuleResource for LanguageServers {
    /// Stops every server without waiting; their processes end within the
    /// grace period of a stopping connection.
    fn shutdown(&self) {
        let mut state = self.state.borrow_mut();
        state.closed = true;
        state.roots = Roots::default();
        state.finding = None;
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
    let path = session.path();
    let mut diagnostics: Vec<Diagnostic> = (diagnostics.into_iter().take(MAX_DIAGNOSTICS))
        .map(|diagnostic| Diagnostic {
            start: text::point(Some(&text), diagnostic.range.start, encoding),
            end: text::point(Some(&text), diagnostic.range.end, encoding),
            severity: match diagnostic.severity {
                Some(DiagnosticSeverity::ERROR) | None => Severity::Error,
                Some(DiagnosticSeverity::WARNING) => Severity::Warning,
                Some(_) => Severity::Note,
            },
            details: Arc::new(details(&diagnostic, (&path, &text), encoding)),
            message: diagnostic.message,
            source: diagnostic.source.unwrap_or_else(|| source.to_owned()),
        })
        .collect();
    // Editors and lists expect them in the order of the text.
    diagnostics.sort_by_key(|diagnostic| (diagnostic.start, diagnostic.end));
    session.set_diagnostics(diagnostics);
}

/// The code, its description and the related places of a server's
/// diagnostic about the document at `path` with `text`. Columns of places in
/// other files count UTF-16 units as characters, because their text is not
/// read.
fn details(
    diagnostic: &lsp_types::Diagnostic,
    (path, text): (&Path, &ropey::Rope),
    encoding: Encoding,
) -> DiagnosticDetails {
    let related = (diagnostic.related_information.iter().flatten()).map(|related| {
        let location = &related.location;
        let file = path_of(&location.uri);
        let text = (file.as_deref() == Some(path)).then_some(text);
        let point = text::point(text, location.range.start, encoding);
        RelatedInformation {
            kind: String::new(),
            message: related.message.clone(),
            place: file.map(|file| (file.into(), point)),
        }
    });
    DiagnosticDetails {
        code: diagnostic.code.as_ref().map(|code| match code {
            NumberOrString::Number(number) => number.to_string(),
            NumberOrString::String(text) => text.clone(),
        }),
        link: (diagnostic.code_description.as_ref())
            .map(|description| description.href.to_string()),
        related: related.collect(),
        ..DiagnosticDetails::default()
    }
}

/// Removes a document's diagnostics, if it has any.
fn clear_diagnostics(session: &DocumentSession) {
    if !session.analysis_diagnostics().is_empty() {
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
    if !server.send(Outgoing::Close { uri }, output) {
        return false;
    }
    if tracked.dirty {
        server.source_changes += 1;
    }
    true
}

/// Starts a new process for the server at `index`, which must have none.
fn start(state: &mut State, index: usize, host: &Host, output: &OutputLog) {
    state.next_generation += 1;
    let generation = state.next_generation;
    let id = RequestId::from(next_request(state));
    let server = &mut state.servers[index];
    server.generation = generation;
    server.analysis_cycle = 0;
    server.semantic_refreshes = 0;
    server.overlay = None;
    server.stderr.clear();
    server.trace.clear();
    server.record("Sent initialize");
    server.state = ServerState::Starting;
    let process = server.process();
    server.options = (server.spec.initialization_options)(&server.root, process.as_ref().ok());
    server.accepts = Accepts::default();
    server.capabilities = Default::default();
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
        initialize_params(
            &server.root,
            root_uri,
            server.options.clone(),
            &server.spec.experimental_capabilities,
        ),
    );
    server.launch = Some(process.clone());
    let process = match process {
        Ok(spec) => spec,
        Err(reason) => {
            fail(server, &reason, output);
            return;
        }
    };
    let status = server.spec.status.as_ref().map(|status| status.method);
    let connection = Connection::start(host, process, initialize, status, move |told, cx| {
        if let Some(servers) = cx.services.get::<LanguageServers>() {
            servers.handle(generation, told, cx);
        }
    });
    server.connection = Some(connection);
    let until = Instant::now() + server.spec.start_timeout;
    server.pending.insert(id, Pending::Initialize { until });
    server.arm_deadline();
    output.append(format!("Starting {}", server.label()), Tone::Muted);
}

/// Stops the server's process and returns the replies of its waiting
/// requests, which end with `reason`. Run them with [`finish`].
fn stop(server: &mut Server, reason: &str) -> Vec<Finished> {
    if let Some(connection) = &server.connection {
        connection.stop();
        server.stopping = true;
    }
    server.progress = Progress::default();
    server.analysis_status = None;
    server.reload_wanted = false;
    server.observer_wake = None;
    server.timeout = None;
    server.answered.clear();
    server
        .pending
        .drain()
        .filter_map(|(_, pending)| match pending {
            Pending::Request { reply, .. } => {
                Some((reply, Err(RequestError::Stopped(reason.to_owned()))))
            }
            Pending::Initialize { .. } => None,
        })
        .collect()
}

/// Serializes replacement with shutdown so a root never has two processes.
fn restart(state: &mut State, index: usize, host: &Host, output: &OutputLog) {
    let server = &mut state.servers[index];
    server.restarts += 1;
    server.refreshing = false;
    server.state = ServerState::Starting;
    if !server.stopping {
        start(state, index, host, output);
    }
}

/// Replaces a process that stopped by itself for `reason`, with `stderr` as its
/// last error output. The user decides about one that never got ready or that
/// stopped too often lately, so that nothing starts again and again.
fn crashed(
    state: &mut State,
    index: usize,
    reason: &str,
    stderr: Vec<String>,
    host: &Host,
    output: &OutputLog,
) -> Vec<Finished> {
    let reason = format!("stopped unexpectedly: {reason}");
    let server = &mut state.servers[index];
    (server.crashes).retain(|crash| crash.elapsed() < CRASH_WINDOW);
    if server.state != ServerState::Ready || server.crashes.len() == MAX_CRASHES {
        server.crashes.clear();
        server.stderr = stderr;
        return fail(server, &reason, output);
    }
    server.crashes.push(Instant::now());
    let news = format!("{reason}. It starts again.");
    output.append(format!("{} {news}", server.label()), Tone::Warning);
    let replies = stop(server, &format!("{} {news}", server.spec.name));
    restart(state, index, host, output);
    let server = &mut state.servers[index];
    // The texts are still those that the last diagnostics are about.
    server.refreshing = !matches!(server.state, ServerState::Failed(_));
    server.record(&format!("The process before {reason}"));
    for line in stderr {
        server.record(&format!("Its error output: {line}"));
    }
    replies
}

/// Stops a server because of an error and tells the user how to recover.
fn fail(server: &mut Server, reason: &str, output: &OutputLog) -> Vec<Finished> {
    let advice = format!("{reason}. {RESTART_HINT}");
    output.append(format!("{} {advice}", server.label()), Tone::Error);
    server.record(reason);
    server.state = ServerState::Failed(reason.to_owned());
    server.refreshing = false;
    stop(server, &format!("{} {advice}", server.spec.name))
}

/// Runs replies after the service's state is released, so they may use it.
fn finish(replies: Vec<Finished>, cx: &mut CommandContext<'_>) {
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
) -> Option<Finished> {
    let pending = server.pending.remove(&response.id)?;
    let (response, pending) = ask_again(server, response, pending, shell, output)?;
    server.close_overlay();
    server.arm_deadline();
    match pending {
        Pending::Initialize { .. } => {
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
                    server.capabilities = result.capabilities;
                    server.state = ServerState::Ready;
                    let initialized =
                        Notification::new(Initialized::METHOD.into(), InitializedParams {});
                    server.send(Outgoing::Message(initialized.into()), output);
                    server.record("Initialized");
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
            question,
            asked,
            loading,
            reply,
            ..
        } => {
            let result = if is_outdated(&question, shell) {
                Err(RequestError::Outdated)
            } else {
                response.response_result.map_err(|error| match error.code {
                    INTERRUPTED => RequestError::Outdated,
                    code => RequestError::Server {
                        code,
                        message: error.message,
                    },
                })
            };
            let Question {
                method, background, ..
            } = question;
            if result.is_ok() {
                server.answered.insert(method.clone());
            }
            if result.is_ok()
                && !background
                && method != DocumentDiagnosticRequest::METHOD
                && (server.timeout.as_ref()).is_some_and(|(failed_at, _)| asked >= *failed_at)
            {
                server.timeout = None;
                server.record("Interactive requests are responding again");
            }
            let loading = (method != DocumentDiagnosticRequest::METHOD
                && (loading || server.progress.is_active()))
            .then(|| server.spec.name.clone());
            let result = match (result, loading) {
                (result, _) if method == ExecuteCommand::METHOD => result.map(|value| Answered {
                    value,
                    loading: None,
                }),
                // It may refuse only because it does not know the project yet.
                (Err(RequestError::Server { .. }), Some(name)) => Err(RequestError::Loading(name)),
                (result, loading) => result.map(|value| Answered { value, loading }),
            };
            Some((reply, result))
        }
    }
}

/// Whether the text or the path of the document that a request is about is
/// another one now. Save As keeps the revision, so the path is compared too.
fn is_outdated(question: &Question, shell: &Shell) -> bool {
    (question.document.as_ref()).is_some_and(|(id, path, revision)| {
        session_of(shell, *id)
            .is_none_or(|session| session.revision() != *revision || session.path() != *path)
    })
}

/// Sends a request once more if the server gave up on it because its own work
/// changed what it knows, such as a finished check, while the document is still
/// the same. The request keeps its number and its deadline, and there is nothing
/// to answer yet. Otherwise returns what was given.
fn ask_again(
    server: &mut Server,
    response: Response,
    pending: Pending,
    shell: &Shell,
    output: &OutputLog,
) -> Option<(Response, Pending)> {
    let interrupted =
        (response.response_result.as_ref()).is_err_and(|error| error.code == INTERRUPTED);
    let again = match &pending {
        // What a command has done so far must not happen twice.
        Pending::Request { question, .. }
            if interrupted
                && question.method != ExecuteCommand::METHOD
                && !is_outdated(question, shell) =>
        {
            let Question { method, params, .. } = question;
            server.record(&format!("Sent {method} again ({})", response.id));
            lsp_server::Request::new(response.id.clone(), method.clone(), params.clone())
        }
        _ => return Some((response, pending)),
    };
    if !server.send(Outgoing::Message(again.into()), output) {
        return Some((response, pending));
    }
    server.pending.insert(response.id, pending);
    None
}

/// Removes expired requests before sending cancellation, so neither a late
/// reply nor the server's failure to read the cancellation can retain a slot.
fn request_deadline(server: &mut Server, shell: &mut Shell) -> Vec<Finished> {
    let now = Instant::now();
    if server.observer_wake.is_some_and(|deadline| deadline <= now) {
        server.observer_wake = None;
    }
    let expired: Vec<_> = (server.pending.iter())
        .filter(|(_, pending)| matches!(pending, Pending::Request { .. }))
        .filter(|(_, pending)| pending.deadline().is_some_and(|when| when <= now))
        .map(|(id, _)| id.clone())
        .collect();
    let mut replies = Vec::new();
    for id in expired {
        let Some(Pending::Request {
            question: Question {
                method, background, ..
            },
            limit: Some(limit),
            reply,
            ..
        }) = server.pending.remove(&id)
        else {
            continue;
        };
        server.send_cancel(&id);
        server.close_overlay();
        if method == DocumentDiagnosticRequest::METHOD {
            continue;
        }
        let reason = format!("did not answer {method} within {} seconds", limit.as_secs(),);
        if background {
            server.record(&format!("Availability probe {reason}"));
            replies.push((reply, Err(RequestError::TimedOut(reason))));
            continue;
        }
        shell.trace_mut().record("language-server.timeout", &reason);
        server.record(&reason);
        shell
            .output()
            .append(format!("{} {reason}.", server.label()), Tone::Error);
        let advice = format!(
            "{} {reason}. Retry the action or use Tools > Restart Language Servers.",
            server.spec.name
        );
        server.timeout = Some((now, reason));
        replies.push((reply, Err(RequestError::TimedOut(advice))));
    }
    server.arm_deadline();
    replies
}

fn initialize_params(
    root: &Path,
    root_uri: Uri,
    options: Value,
    experimental: &Value,
) -> InitializeParams {
    let name = folder_name(root);
    InitializeParams {
        workspace_folders: Some(vec![WorkspaceFolder {
            uri: root_uri,
            name,
        }]),
        initialization_options: Some(options),
        trace: Some(lsp_types::TraceValue::Messages),
        capabilities: ClientCapabilities {
            experimental: Some(experimental.clone()).filter(|value| !value.is_null()),
            window: Some(lsp_types::WindowClientCapabilities {
                work_done_progress: Some(true),
                ..Default::default()
            }),
            text_document: Some(TextDocumentClientCapabilities {
                semantic_tokens: Some(crate::window::semantic::capabilities()),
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
                declaration: Some(GotoCapability {
                    dynamic_registration: Some(false),
                    link_support: Some(true),
                }),
                type_definition: Some(GotoCapability {
                    dynamic_registration: Some(false),
                    link_support: Some(true),
                }),
                implementation: Some(GotoCapability {
                    dynamic_registration: Some(false),
                    link_support: Some(true),
                }),
                call_hierarchy: Some(lsp_types::CallHierarchyClientCapabilities {
                    dynamic_registration: Some(false),
                }),
                references: Some(ReferenceClientCapabilities {
                    dynamic_registration: Some(false),
                }),
                document_highlight: Some(DocumentHighlightClientCapabilities {
                    dynamic_registration: Some(false),
                }),
                folding_range: Some(lsp_types::FoldingRangeClientCapabilities {
                    dynamic_registration: Some(false),
                    ..Default::default()
                }),
                document_symbol: Some(DocumentSymbolClientCapabilities {
                    hierarchical_document_symbol_support: Some(true),
                    ..DocumentSymbolClientCapabilities::default()
                }),
                completion: Some(CompletionClientCapabilities {
                    completion_item: Some(CompletionItemCapability {
                        snippet_support: Some(true),
                        preselect_support: Some(true),
                        insert_replace_support: Some(true),
                        insert_text_mode_support: Some(InsertTextModeSupport {
                            value_set: vec![
                                InsertTextMode::AS_IS,
                                InsertTextMode::ADJUST_INDENTATION,
                            ],
                        }),
                        label_details_support: Some(true),
                        deprecated_support: Some(true),
                        tag_support: Some(TagSupport {
                            value_set: vec![CompletionItemTag::DEPRECATED],
                        }),
                        documentation_format: Some(vec![
                            MarkupKind::Markdown,
                            MarkupKind::PlainText,
                        ]),
                        resolve_support: Some(CompletionItemCapabilityResolveSupport {
                            // Some servers only advertise resolve if documentation
                            // or detail can also be deferred.
                            properties: vec!["additionalTextEdits".into(), "documentation".into()],
                        }),
                        ..CompletionItemCapability::default()
                    }),
                    context_support: Some(true),
                    ..CompletionClientCapabilities::default()
                }),
                inlay_hint: Some(InlayHintClientCapabilities::default()),
                hover: Some(HoverClientCapabilities {
                    content_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
                    ..HoverClientCapabilities::default()
                }),
                signature_help: Some(SignatureHelpClientCapabilities {
                    signature_information: Some(SignatureInformationSettings {
                        documentation_format: Some(vec![
                            MarkupKind::Markdown,
                            MarkupKind::PlainText,
                        ]),
                        parameter_information: Some(ParameterInformationSettings {
                            label_offset_support: Some(false),
                        }),
                        active_parameter_support: Some(true),
                    }),
                    ..SignatureHelpClientCapabilities::default()
                }),
                rename: Some(RenameClientCapabilities {
                    prepare_support: Some(true),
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
                    disabled_support: Some(true),
                    data_support: Some(true),
                    resolve_support: Some(CodeActionCapabilityResolveSupport {
                        properties: vec!["edit".into()],
                    }),
                    ..CodeActionClientCapabilities::default()
                }),
                ..TextDocumentClientCapabilities::default()
            }),
            workspace: Some(WorkspaceClientCapabilities {
                apply_edit: Some(true),
                execute_command: Some(lsp_types::DynamicRegistrationClientCapabilities {
                    dynamic_registration: Some(false),
                }),
                semantic_tokens: Some(lsp_types::SemanticTokensWorkspaceClientCapabilities {
                    refresh_support: Some(true),
                }),
                symbol: Some(lsp_types::WorkspaceSymbolClientCapabilities {
                    dynamic_registration: Some(false),
                    ..Default::default()
                }),
                workspace_edit: Some(WorkspaceEditClientCapabilities {
                    document_changes: Some(true),
                    resource_operations: Some(vec![
                        lsp_types::ResourceOperationKind::Create,
                        lsp_types::ResourceOperationKind::Rename,
                        lsp_types::ResourceOperationKind::Delete,
                    ]),
                    ..WorkspaceEditClientCapabilities::default()
                }),
                file_operations: Some(lsp_types::WorkspaceFileOperationsClientCapabilities {
                    will_rename: Some(true),
                    ..Default::default()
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
            version: None,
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

/// Whether the answer to `method` can depend on the code of the whole project.
fn searches_project(method: &str) -> bool {
    [
        CallHierarchyIncomingCalls::METHOD,
        GotoImplementation::METHOD,
        References::METHOD,
        Rename::METHOD,
        WillRenameFiles::METHOD,
        WorkspaceSymbolRequest::METHOD,
        crate::window::assist::replace::METHOD,
    ]
    .contains(&method)
}

fn session_of(shell: &Shell, document: DocumentId) -> Option<DocumentSession> {
    file_session(shell.document(document)?)
}

/// The session for a file that can still be synchronized with the server.
pub(crate) fn file_session(document: &Document) -> Option<DocumentSession> {
    document
        .provider
        .analysis_session()
        .filter(|session| !session.removed_by_edit())
}

/// The open document whose editing session shows `file`.
pub(crate) fn open_session(shell: &Shell, file: &Path) -> Option<(DocumentId, DocumentSession)> {
    shell.documents().iter().find_map(|document| {
        let session = document.provider.analysis_session()?;
        (session.backing_path().as_deref() == Some(file)).then_some((document.id, session))
    })
}

/// The last part of `path`, for messages.
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The path of a `file:` URI.
pub fn path_of(uri: &Uri) -> Option<PathBuf> {
    url::Url::parse(uri.as_str()).ok()?.to_file_path().ok()
}

/// The `file:` URI of an absolute path.
pub fn file_uri(path: &Path) -> Option<Uri> {
    url::Url::from_file_path(path).ok()?.as_str().parse().ok()
}
