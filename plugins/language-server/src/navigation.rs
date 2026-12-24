//! Cursor navigation, workspace symbol search and their shared Navigation view.
//!
//! One search runs at a time; a new one withdraws the one still waiting. An
//! answer for text that changed meanwhile is refused by
//! [`LanguageServers::request`], and a listed result that no longer means
//! what the server meant is marked outdated and refused (see [`crate::found`]).
//! A result in a closed file is opened first; the cursor is placed once the
//! Editor has loaded its text, and only if that text is the one the server
//! read and the document has not changed in between. Once such a file is
//! loaded, its other results are checked against that text at once.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};

use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyIncomingCallsParams, CallHierarchyItem,
    CallHierarchyOutgoingCall, CallHierarchyOutgoingCallsParams, CallHierarchyPrepareParams,
    GotoDefinitionParams, GotoDefinitionResponse, Location, OneOf, Position, ReferenceContext,
    ReferenceParams, TextDocumentIdentifier, TextDocumentPositionParams, Uri,
    WorkspaceSymbolParams, WorkspaceSymbolResponse,
    request::{
        CallHierarchyIncomingCalls, CallHierarchyOutgoingCalls, CallHierarchyPrepare,
        GotoDeclaration, GotoDefinition, GotoImplementation, GotoTypeDefinition, References,
        Request as _, WorkspaceSymbolRequest,
    },
};
use retrowork_platform::{
    CommandContext, CommandError, DocumentId, DocumentObserver, FilterModel, FocusTarget, Inbox,
    Reveal, Shell, TableColumn, TableModel, TableRow, TextPoint, Tone, ViewContent, ViewEvent,
    ViewId, ViewProvider, document_session::DocumentSession,
};
use serde_json::Value;

use crate::{
    LanguageServers, RequestError, RequestHandle, VIEW_LOCATIONS,
    files::{FileWorker, Looks},
    found::{self, Found, Loaded, Seen, file_name},
    servers::path_of,
    symbols,
    text::{self, Encoding},
};

/// Results listed at most; a server that answers with more has the rest
/// ignored.
pub const MAX_RESULTS: usize = 1000;

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Query {
    Definition,
    Declaration,
    TypeDefinition,
    Implementations,
    CallHierarchy,
    WorkspaceSymbols,
    References,
    Symbols,
}

impl Query {
    fn method(self) -> &'static str {
        match self {
            Self::Definition => GotoDefinition::METHOD,
            Self::Declaration => GotoDeclaration::METHOD,
            Self::TypeDefinition => GotoTypeDefinition::METHOD,
            Self::Implementations => GotoImplementation::METHOD,
            Self::CallHierarchy => CallHierarchyPrepare::METHOD,
            Self::WorkspaceSymbols => WorkspaceSymbolRequest::METHOD,
            Self::References => References::METHOD,
            Self::Symbols => symbols::METHOD,
        }
    }

    fn params(self, document: TextDocumentIdentifier, position: Position, subject: &str) -> Value {
        let at = TextDocumentPositionParams {
            text_document: document.clone(),
            position,
        };
        let value = match self {
            Self::Definition | Self::Declaration | Self::TypeDefinition | Self::Implementations => {
                serde_json::to_value(GotoDefinitionParams {
                    text_document_position_params: at,
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                })
            }
            Self::CallHierarchy => serde_json::to_value(CallHierarchyPrepareParams {
                text_document_position_params: at,
                work_done_progress_params: Default::default(),
            }),
            Self::WorkspaceSymbols => serde_json::to_value(WorkspaceSymbolParams {
                query: subject.to_owned(),
                ..Default::default()
            }),
            Self::References => serde_json::to_value(ReferenceParams {
                text_document_position: at,
                context: ReferenceContext {
                    include_declaration: true,
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            }),
            Self::Symbols => return symbols::params(document),
        };
        value.expect("protocol parameters serialize")
    }

    /// The command's title, for menus and messages.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Definition => "Go to Definition",
            Self::Declaration => "Go to Declaration",
            Self::TypeDefinition => "Go to Type Definition",
            Self::Implementations => "Go to Implementations",
            Self::CallHierarchy => "Show Call Hierarchy",
            Self::WorkspaceSymbols => "Go to Symbol in Workspace",
            Self::References => "Find References",
            Self::Symbols => "Document Symbols",
        }
    }

    /// Describes `count` results about `subject`, a word or a file name.
    fn summary(self, count: usize, subject: &str) -> String {
        let (one, many, relation) = match self {
            Self::Definition => ("definition", "definitions", "of"),
            Self::Declaration => ("declaration", "declarations", "of"),
            Self::TypeDefinition => ("type definition", "type definitions", "of"),
            Self::Implementations => ("implementation", "implementations", "of"),
            Self::CallHierarchy => ("call", "calls", "for"),
            Self::WorkspaceSymbols => ("symbol", "symbols", "matching"),
            Self::References => ("reference", "references", "to"),
            Self::Symbols => ("symbol", "symbols", "in"),
        };
        match count {
            0 => format!("No {many} {relation} `{subject}` found"),
            1 => format!("1 {one} {relation} `{subject}`"),
            count => format!("{count} {many} {relation} `{subject}`"),
        }
    }
}

/// The latest results, shown in the Navigation view.
#[derive(Default)]
struct Results {
    /// The search that found them; `None` before the first.
    query: Option<Query>,
    summary: String,
    found: Vec<Found>,
    /// The folder listed paths are relative to.
    base: PathBuf,
    selected: Option<usize>,
    /// Workspace and call results also depend on their originating search.
    source: Option<Arc<Answer>>,
}

/// The source and server selected when the symbol search was opened.
struct WorkspaceSearch {
    document: DocumentId,
    path: PathBuf,
    generation: Option<u64>,
    text: String,
}

/// A jump waiting for its target file to load, with the search to recheck.
struct PendingJump {
    sequence: u64,
    document: Option<DocumentId>,
    previous_reveal: Option<Reveal>,
    found: Found,
    refusal: String,
    source: Option<Arc<Answer>>,
    focus_editor: bool,
}

/// The searches of the application and their latest results.
pub struct Navigation {
    servers: Rc<LanguageServers>,
    inbox: Inbox,
    pending: RefCell<Option<RequestHandle>>,
    /// Numbers searches, so the answer of a superseded one is not shown.
    serial: Cell<u64>,
    results: RefCell<Results>,
    workspace: RefCell<Option<WorkspaceSearch>>,
    /// Looks at the files of the latest answer.
    files: FileWorker,
    opening: RefCell<Option<PendingJump>>,
    /// Invalidates cursor moves that were already queued before a new action.
    jump_sequence: Cell<u64>,
}

impl Navigation {
    /// Searches through `servers`, whose answers' files `files` looks at.
    pub(crate) fn new(servers: Rc<LanguageServers>, inbox: Inbox, files: FileWorker) -> Self {
        Self {
            servers,
            inbox,
            pending: RefCell::default(),
            serial: Cell::new(0),
            results: RefCell::default(),
            workspace: RefCell::default(),
            files,
            opening: RefCell::default(),
            jump_sequence: Cell::new(0),
        }
    }

    /// Withdraws any pending or queued jump before a new search or selection.
    fn cancel_jump(&self) {
        self.opening.take();
        self.jump_sequence.set(self.jump_sequence.get() + 1);
    }

    /// Opens the place of a current result. A file that was closed when the
    /// answer arrived and has not loaded since is opened first; its cursor
    /// moves once its text has loaded and is found to be the text the server
    /// read. When it has loaded already, the jump names its place at once, so
    /// that a place left in the same file is remembered. The caller has
    /// already withdrawn the previous jump.
    fn open(
        &self,
        found: &Found,
        refusal: String,
        source: Option<Arc<Answer>>,
        definition: bool,
        shell: &mut Shell,
    ) {
        if let Some(answer) = &source {
            shell.use_dependency_workspace(&found.file, &answer.root);
        }
        let open = |shell: &mut Shell, point| {
            if definition {
                retrowork_editor::open_search_match(shell, &found.file, point);
                shell.request_focus(FocusTarget::DocumentEditor);
            } else {
                retrowork_editor::open_source(shell, &found.file, point);
            }
        };
        let loaded = Loaded::find(shell, &found.file);
        match (&found.seen, found.point(shell), loaded) {
            (Seen::Open(..), Some(point), _) => open(shell, point),
            (Seen::Closed(_) | Seen::Normalized(_), _, Some(loaded))
                if found.matches(&loaded.text) =>
            {
                let point = found.point_in(&loaded.text);
                open(shell, point);
            }
            (Seen::Closed(_) | Seen::Normalized(_), _, Some(_)) => shell.set_status(refusal),
            _ => {
                *self.opening.borrow_mut() = Some(PendingJump {
                    sequence: self.jump_sequence.get(),
                    document: source_document(shell, &found.file).map(|doc| doc.id),
                    previous_reveal: source_reveal(shell, &found.file),
                    found: found.clone(),
                    refusal,
                    source,
                    focus_editor: definition,
                });
                retrowork_editor::go_to_source_file(shell, &found.file);
            }
        }
    }

    /// Opens an adapter result using its captured source revision or digest.
    pub fn open_location(&self, location: &SourceLocation, root: &Path, shell: &mut Shell) {
        self.cancel_jump();
        let found = &location.0;
        let refusal = format!(
            "This result does not reflect the current text of {}; reopen the source tree",
            file_name(&found.file)
        );
        if !found.is_current(shell) {
            shell.set_status(refusal);
            return;
        }
        shell.use_dependency_workspace(&found.file, root);
        self.open(found, refusal, None, false, shell);
    }

    /// Why this search cannot run now, for command availability.
    pub(crate) fn available(&self, shell: &Shell, query: Query) -> Result<(), String> {
        available(&self.servers, shell, query.method())
    }

    /// Cancels the pending request and file reads before replacing their results.
    fn begin_search(&self) -> u64 {
        if let Some(previous) = self.pending.take() {
            self.servers.cancel(&previous);
        }
        self.cancel_jump();
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        self.files.cancel();
        serial
    }

    /// Starts a search from the cursor or a supplied definition position.
    /// Workspace symbol search focuses its own field.
    pub(crate) fn search(
        self: &Rc<Self>,
        query: Query,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (document, session) = active_session(cx.shell)?;
        if query == Query::WorkspaceSymbols {
            self.begin_search();
            *self.workspace.borrow_mut() = Some(WorkspaceSearch {
                document,
                path: session.path(),
                generation: self.servers.generation(document),
                text: String::new(),
            });
            *self.results.borrow_mut() = Results {
                query: Some(query),
                summary: "Type a symbol name to search the workspace.".into(),
                ..Results::default()
            };
            let view = ViewId::literal(VIEW_LOCATIONS);
            cx.shell.show_view(view.clone());
            cx.shell.request_focus(FocusTarget::ViewInput(view));
            return Ok(());
        }
        if self.workspace.take().is_some() {
            *self.results.borrow_mut() = Results::default();
        }
        let point = match cx.args.filter(|_| query == Query::Definition) {
            Some(args) => serde_json::from_value::<TextPoint>(args.clone())
                .map_err(|error| CommandError::InvalidArguments(error.to_string()))?,
            None => session.cursor(),
        };
        let subject = match query {
            Query::Symbols => file_name(&session.path()),
            _ => text::word_at(&session.text(), point),
        };
        self.begin_search();
        self.ask(query, document, session, point, subject, cx)
    }

    /// Discards old matches as soon as the text changes. The search stays on
    /// the server selected when it was opened, even if a result opened a file.
    fn search_workspace(
        self: &Rc<Self>,
        text: String,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (document, path, generation, subject) = {
            let mut workspace = self.workspace.borrow_mut();
            let Some(search) = workspace.as_mut().filter(|search| search.text != text) else {
                return Ok(());
            };
            search.text = text;
            (
                search.document,
                search.path.clone(),
                search.generation,
                search.text.trim().to_owned(),
            )
        };
        self.begin_search();
        let query = Query::WorkspaceSymbols;
        *self.results.borrow_mut() = Results {
            query: Some(query),
            summary: if subject.is_empty() {
                "Type a symbol name to search the workspace.".into()
            } else {
                format!("Searching for `{subject}`…")
            },
            ..Results::default()
        };
        if subject.is_empty() {
            return Ok(());
        }
        let session = cx
            .shell
            .document(document)
            .and_then(|doc| doc.provider.analysis_session())
            .filter(|session| {
                session.path() == path && self.servers.generation(document) == generation
            });
        let result = match session {
            Some(session) => self.ask(query, document, session, TextPoint::default(), subject, cx),
            None => Err(CommandError::failed(
                "The source or language server changed. Run Go to Symbol in Workspace again.",
            )),
        };
        if let Err(error) = &result {
            self.results.borrow_mut().summary = error.to_string();
        }
        result
    }

    /// Queues a request against the current text and remembers the text of
    /// open targets before the server can answer.
    fn ask(
        self: &Rc<Self>,
        query: Query,
        document: DocumentId,
        session: DocumentSession,
        point: TextPoint,
        subject: String,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let serial = self.serial.get();
        self.servers.documents_changed(cx.shell);
        let origin = session.path();
        let encoding = self.servers.encoding(document);
        let position = if query == Query::WorkspaceSymbols {
            Position::default()
        } else {
            text::position(&session.text(), point, encoding)
        };
        let params_subject = subject.clone();
        let status = format!("{}: asking about `{subject}`…", query.title());
        let root = self
            .servers
            .root(document)
            .or_else(|| origin.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        let answer = Answer {
            serial,
            query,
            subject,
            document,
            origin,
            revision: session.revision(),
            generation: self.servers.generation(document),
            root,
            encoding,
        };
        let open = answer.open_documents(&self.servers, cx.shell);
        let this = Rc::clone(self);
        let handle = self
            .servers
            .request_synced(
                cx.shell,
                document,
                query.method(),
                |identifier| query.params(identifier, position, &params_subject),
                move |result, cx| {
                    if serial != this.serial.get() {
                        return;
                    }
                    this.pending.take();
                    if query == Query::CallHierarchy {
                        this.prepare_calls(answer, open, result, cx);
                    } else {
                        this.answer(answer, open, result, cx);
                    }
                },
            )
            .map_err(|error| CommandError::failed(format!("{}: {error}", query.title())))?;
        *self.pending.borrow_mut() = Some(handle);
        cx.shell.set_status(status);
        Ok(())
    }

    /// Reads the ordinary navigation replies and checks the files they name.
    fn answer(
        &self,
        answer: Answer,
        open: OpenDocuments,
        result: Result<crate::servers::Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        let places = decode_reply(result, |value| answer.places(value));
        self.read_results(answer, open, places, cx);
    }

    /// Expands the server's prepared call items one request at a time so
    /// cancellation always withdraws the current stage.
    fn prepare_calls(
        self: &Rc<Self>,
        answer: Answer,
        open: OpenDocuments,
        result: Result<crate::servers::Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        let items = decode_reply(result, decode_list::<CallHierarchyItem>);
        match items {
            Ok(items) => self.next_calls(CallSearch::new(answer, open, items), cx),
            Err(error) => self.report(answer.query, &error, cx),
        }
    }

    /// Requests one direction for a prepared item and publishes the complete
    /// list only after both directions have answered for every retained item.
    fn next_calls(self: &Rc<Self>, mut search: CallSearch, cx: &mut CommandContext<'_>) {
        let query = search.answer.query;
        if !search.answer.is_current(&self.servers, cx.shell) {
            self.report(query, &RequestError::Outdated.to_string(), cx);
            return;
        }
        let Some((item, direction)) = search.remaining.pop_front() else {
            let places = search.incoming.into_iter().chain(search.outgoing).collect();
            self.read_results(search.answer, search.open, Ok(places), cx);
            return;
        };
        let params = direction.params(item);
        let this = Rc::clone(self);
        let request = self.servers.request_with_loading(
            cx.shell,
            search.answer.document,
            direction.method(),
            |_| params,
            move |result, cx| {
                if search.answer.serial != this.serial.get() {
                    return;
                }
                this.pending.take();
                match direction.places(result, search.space(direction)) {
                    Ok(places) => {
                        search.extend(direction, places);
                        this.next_calls(search, cx);
                    }
                    Err(error) => this.report(query, &error, cx),
                }
            },
        );
        match request {
            Ok(handle) => *self.pending.borrow_mut() = Some(handle),
            Err(error) => self.report(query, &error.to_string(), cx),
        }
    }

    /// Reports an error without leaving the symbol search marked as pending.
    fn report(&self, query: Query, error: &str, cx: &mut CommandContext<'_>) {
        let message = format!("{}: {error}", query.title());
        if query == Query::WorkspaceSymbols {
            self.results.borrow_mut().summary = message.clone();
        }
        cx.shell.output().append(&message, Tone::Warning);
        cx.shell.set_status(message);
    }

    /// Checks the files on the worker before showing the results.
    fn read_results(
        &self,
        answer: Answer,
        open: OpenDocuments,
        places: Result<Vec<Place>, String>,
        cx: &mut CommandContext<'_>,
    ) {
        let query = answer.query;
        let places = match places {
            Ok(places) => places,
            Err(error) => {
                self.report(query, &error, cx);
                return;
            }
        };
        let mut paths: Vec<PathBuf> = places.iter().map(|place| place.path.clone()).collect();
        paths.sort();
        paths.dedup();
        let inbox = cx.services.inbox();
        let submitted = self.files.submit(paths, move |looks| {
            let _ = inbox.post_blocking(Box::new(move |cx| {
                if let Some(navigation) = cx.services.get::<Navigation>() {
                    navigation.show(answer, places, &looks, &open, cx);
                }
            }));
        });
        if let Err(error) = submitted {
            self.report(
                query,
                &format!("cannot read the files of the results: {error}"),
                cx,
            );
        }
    }

    /// Opens a single current jump target or replaces the Navigation results.
    /// Nothing is shown if the document asked about was edited, saved under
    /// another name or closed while the results' files were read.
    fn show(
        &self,
        answer: Answer,
        places: Vec<Place>,
        looks: &Looks,
        open: &OpenDocuments,
        cx: &mut CommandContext<'_>,
    ) {
        if answer.serial != self.serial.get() {
            return;
        }
        let query = answer.query;
        if !answer.is_current(&self.servers, cx.shell) {
            self.report(query, &RequestError::Outdated.to_string(), cx);
            return;
        }
        let mut found = answer.found(places, looks, open);
        if query == Query::Definition {
            let mut destinations = HashSet::new();
            found.retain(|item| destinations.insert((item.file.clone(), item.position)));
        }
        if matches!(
            query,
            Query::Definition | Query::Declaration | Query::TypeDefinition | Query::Implementations
        ) && let [destination] = found.as_slice()
        {
            let refusal = outdated(destination, query);
            if destination.is_current(cx.shell) {
                self.cancel_jump();
                self.open(
                    destination,
                    refusal,
                    None,
                    query == Query::Definition,
                    cx.shell,
                );
                return;
            }
            if query == Query::Definition {
                cx.shell.set_status(refusal);
                return;
            }
        }
        let summary = query.summary(found.len(), &answer.subject);
        cx.shell.set_status(&summary);
        let listed = !found.is_empty();
        let base = found::common_folder(&answer.root, &found);
        *self.results.borrow_mut() = Results {
            query: Some(query),
            summary,
            base,
            found,
            selected: (query == Query::WorkspaceSymbols && listed).then_some(0),
            source: matches!(query, Query::WorkspaceSymbols | Query::CallHierarchy)
                .then(|| Arc::new(answer)),
        };
        if listed && query != Query::WorkspaceSymbols {
            cx.shell.show_view(ViewId::literal(VIEW_LOCATIONS));
        }
    }
}

fn invalid(error: serde_json::Error) -> String {
    format!("the server sent an invalid answer ({error})")
}

fn decode_list<T: serde::de::DeserializeOwned>(value: Value) -> Result<Vec<T>, String> {
    serde_json::from_value::<Option<Vec<T>>>(value)
        .map(Option::unwrap_or_default)
        .map_err(invalid)
}

/// Distinguishes an empty reply during server loading from a finished search.
fn decode_reply<T>(
    result: Result<crate::servers::Answered, RequestError>,
    decode: impl FnOnce(Value) -> Result<Vec<T>, String>,
) -> Result<Vec<T>, String> {
    let result = result.map_err(|error| error.to_string())?;
    let values = decode(result.value)?;
    if let Some(name) = result.loading
        && values.is_empty()
    {
        return Err(RequestError::Loading(name).to_string());
    }
    Ok(values)
}

/// Bounds follow-up requests when a cursor resolves to several call items.
const MAX_CALL_ITEMS: usize = 8;

#[derive(Clone, Copy)]
enum Direction {
    Incoming,
    Outgoing,
}

impl Direction {
    fn method(self) -> &'static str {
        match self {
            Self::Incoming => CallHierarchyIncomingCalls::METHOD,
            Self::Outgoing => CallHierarchyOutgoingCalls::METHOD,
        }
    }

    fn params(self, item: CallHierarchyItem) -> Value {
        match self {
            Self::Incoming => serde_json::to_value(CallHierarchyIncomingCallsParams {
                item,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            }),
            Self::Outgoing => serde_json::to_value(CallHierarchyOutgoingCallsParams {
                item,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            }),
        }
        .expect("protocol parameters serialize")
    }

    /// Checks the raw reply for incomplete analysis before filtering and
    /// limiting the rows of callers or callees.
    fn places(
        self,
        result: Result<crate::servers::Answered, RequestError>,
        limit: usize,
    ) -> Result<Vec<Place>, String> {
        fn place(item: CallHierarchyItem, kind: &str) -> Option<Place> {
            Some(Place {
                name: item.name,
                kind: kind.into(),
                path: path_of(&item.uri)?,
                start: item.selection_range.start,
            })
        }

        Ok(match self {
            Self::Incoming => decode_reply(result, decode_list::<CallHierarchyIncomingCall>)?
                .into_iter()
                .filter_map(|call| place(call.from, "incoming call"))
                .take(limit)
                .collect(),
            Self::Outgoing => decode_reply(result, decode_list::<CallHierarchyOutgoingCall>)?
                .into_iter()
                .filter_map(|call| place(call.to, "outgoing call"))
                .take(limit)
                .collect(),
        })
    }
}

/// Accumulates both directions for the same origin revision and server.
struct CallSearch {
    answer: Answer,
    open: OpenDocuments,
    remaining: VecDeque<(CallHierarchyItem, Direction)>,
    incoming: Vec<Place>,
    outgoing: Vec<Place>,
}

impl CallSearch {
    fn new(answer: Answer, open: OpenDocuments, items: Vec<CallHierarchyItem>) -> Self {
        let remaining = items
            .into_iter()
            .take(MAX_CALL_ITEMS)
            .flat_map(|item| {
                [
                    (item.clone(), Direction::Incoming),
                    (item, Direction::Outgoing),
                ]
            })
            .collect();
        Self {
            answer,
            open,
            remaining,
            incoming: Vec::new(),
            outgoing: Vec::new(),
        }
    }

    fn space(&self, direction: Direction) -> usize {
        let used = match direction {
            Direction::Incoming => self.incoming.len(),
            Direction::Outgoing => self.outgoing.len(),
        };
        MAX_RESULTS / 2 - used
    }

    fn extend(&mut self, direction: Direction, places: Vec<Place>) {
        match direction {
            Direction::Incoming => &mut self.incoming,
            Direction::Outgoing => &mut self.outgoing,
        }
        .extend(places);
    }
}

/// What is needed to understand an answer.
struct Answer {
    /// The search it answers.
    serial: u64,
    query: Query,
    /// The word searched for, or the file name of the document.
    subject: String,
    /// The document asked about, its path and its revision then.
    document: DocumentId,
    origin: PathBuf,
    revision: u64,
    generation: Option<u64>,
    /// The folder the server analyses, where listed paths start at most.
    root: PathBuf,
    encoding: Encoding,
}

/// The text of open documents when the request was sent, by path.
type OpenDocuments = HashMap<PathBuf, Seen>;

/// A place as the server names it, with the path of its file URI.
struct Place {
    name: String,
    kind: String,
    path: PathBuf,
    start: Position,
}

impl Answer {
    /// Whether the source still has the same path, revision and serving process.
    fn is_current(&self, servers: &LanguageServers, shell: &Shell) -> bool {
        self.generation == servers.generation(self.document)
            && (shell.document(self.document))
                .and_then(|document| document.provider.analysis_session())
                .is_some_and(|session| {
                    session.revision() == self.revision && session.path() == self.origin
                })
    }

    /// The places in a server's answer, in the server's order, at most
    /// [`MAX_RESULTS`]. Places outside files are left out.
    fn places(&self, value: Value) -> Result<Vec<Place>, String> {
        let at = |name: &str, kind: &str, uri: &Uri, start: Position| {
            Some(Place {
                name: name.to_owned(),
                kind: kind.to_owned(),
                path: path_of(uri)?,
                start,
            })
        };
        let subject = self.subject.as_str();
        let places = match self.query {
            Query::Definition
            | Query::Declaration
            | Query::TypeDefinition
            | Query::Implementations => {
                let kind = match self.query {
                    Query::Declaration => "declaration",
                    Query::TypeDefinition => "type definition",
                    Query::Implementations => "implementation",
                    _ => "definition",
                };
                match serde_json::from_value::<Option<GotoDefinitionResponse>>(value)
                    .map_err(invalid)?
                {
                    None => Vec::new(),
                    Some(GotoDefinitionResponse::Scalar(location)) => {
                        (at(subject, kind, &location.uri, location.range.start))
                            .into_iter()
                            .collect()
                    }
                    Some(GotoDefinitionResponse::Array(locations)) => (locations.iter())
                        .filter_map(|location| {
                            at(subject, kind, &location.uri, location.range.start)
                        })
                        .take(MAX_RESULTS)
                        .collect(),
                    Some(GotoDefinitionResponse::Link(links)) => (links.iter())
                        .filter_map(|link| {
                            let start = link.target_selection_range.start;
                            at(subject, kind, &link.target_uri, start)
                        })
                        .take(MAX_RESULTS)
                        .collect(),
                }
            }
            Query::References => serde_json::from_value::<Option<Vec<Location>>>(value)
                .map_err(invalid)?
                .unwrap_or_default()
                .iter()
                .filter_map(|location| {
                    at(subject, "reference", &location.uri, location.range.start)
                })
                .take(MAX_RESULTS)
                .collect(),
            Query::Symbols => symbols::decode(value, &self.origin)
                .map_err(invalid)?
                .into_iter()
                .map(|symbol| Place {
                    name: format!("{}{}", "  ".repeat(symbol.depth), symbol.name),
                    kind: format!("{:?}", symbol.kind),
                    path: symbol.path,
                    start: symbol.selection,
                })
                .collect(),
            Query::WorkspaceSymbols => {
                match serde_json::from_value::<Option<WorkspaceSymbolResponse>>(value)
                    .map_err(invalid)?
                {
                    None => Vec::new(),
                    Some(WorkspaceSymbolResponse::Flat(symbols)) => symbols
                        .iter()
                        .filter_map(|symbol| {
                            let location = &symbol.location;
                            at(
                                &symbol.name,
                                &format!("{:?}", symbol.kind),
                                &location.uri,
                                location.range.start,
                            )
                        })
                        .take(MAX_RESULTS)
                        .collect(),
                    Some(WorkspaceSymbolResponse::Nested(symbols)) => symbols
                        .iter()
                        .filter_map(|symbol| {
                            let OneOf::Left(location) = &symbol.location else {
                                return None;
                            };
                            at(
                                &symbol.name,
                                &format!("{:?}", symbol.kind),
                                &location.uri,
                                location.range.start,
                            )
                        })
                        .take(MAX_RESULTS)
                        .collect(),
                }
            }
            Query::CallHierarchy => unreachable!("call hierarchy uses multiple replies"),
        };
        Ok(places)
    }

    /// What every open document with an editing session is, by its path:
    /// its revision, if the answering server had that text or the document
    /// has no unsaved edits, and otherwise unknown to the server.
    fn open_documents(&self, servers: &LanguageServers, shell: &Shell) -> OpenDocuments {
        (shell.documents().iter())
            .filter_map(|document| {
                let session = document.provider.analysis_session()?;
                let path = session.backing_path()?;
                let revision = session.revision();
                let seen = if servers.has_text(self.document, document.id, revision)
                    || !session.status().dirty
                {
                    Seen::Open(document.id, revision)
                } else {
                    Seen::Unknown
                };
                Some((path, seen))
            })
            .collect()
    }

    /// Associates each place with the worker's file identity and the known
    /// text, either a recorded open revision or the digest read from disk.
    fn found(&self, places: Vec<Place>, looks: &Looks, open: &OpenDocuments) -> Vec<Found> {
        (places.into_iter())
            .filter_map(|place| {
                let looked = looks.get(&place.path)?;
                let file = looked.identity.clone();
                let seen = (open.get(&file).cloned())
                    .unwrap_or_else(|| Seen::Closed(looked.digest.clone()));
                Some(Found {
                    name: place.name,
                    kind: place.kind,
                    position: place.start,
                    encoding: self.encoding,
                    seen,
                    file,
                })
            })
            .collect()
    }
}

/// The active document and its source session.
pub(crate) fn active_session(shell: &Shell) -> Result<(DocumentId, DocumentSession), CommandError> {
    shell
        .active_document()
        .and_then(|document| Some((document.id, crate::servers::file_session(document)?)))
        .ok_or_else(|| CommandError::failed("Open a source file first"))
}

/// Explains why a source cannot answer a request at the moment.
pub(crate) fn available(
    servers: &LanguageServers,
    shell: &Shell,
    method: &str,
) -> Result<(), String> {
    let (document, _) = active_session(shell).map_err(|error| error.to_string())?;
    servers
        .check(document, method)
        .map_err(|error| error.to_string())
}

impl DocumentObserver for Navigation {
    /// Places the cursor of a file opened for a result once its text has
    /// loaded, or says why it does not.
    fn documents_changed(&self, shell: &Shell) {
        let Some(mut jump) = self.opening.take() else {
            return;
        };
        let Some(document) = source_document(shell, &jump.found.file) else {
            return;
        };
        let id = document.id;
        if jump.document.is_some_and(|original| original != id)
            || !is_active(shell, id)
            || source_reveal(shell, &jump.found.file) != jump.previous_reveal
        {
            return;
        }
        jump.document = Some(id);
        let Some(loaded) = Loaded::find(shell, &jump.found.file) else {
            self.opening.replace(Some(jump));
            return;
        };
        let point = jump
            .found
            .matches(&loaded.text)
            .then(|| jump.found.point_in(&loaded.text));
        let (file, refusal) = (jump.found.file.clone(), jump.refusal.clone());
        let sequence = jump.sequence;
        let previous_reveal = jump.previous_reveal;
        let source = jump.source.clone();
        let focus_editor = jump.focus_editor;
        // The observer cannot move the cursor. Recheck the pending jump,
        // its origin if tracked, and the target when the inbox delivers it.
        let posted = self.inbox.try_post(Box::new(move |cx| {
            let Some(navigation) = cx.services.get::<Navigation>() else {
                return;
            };
            if sequence != navigation.jump_sequence.get()
                || !is_active(cx.shell, id)
                || source_reveal(cx.shell, &file) != previous_reveal
            {
                return;
            }
            if let Some(source) = source
                && !source.is_current(&navigation.servers, cx.shell)
            {
                cx.shell.set_status(outdated_search(source.query));
                return;
            }
            if reveal(cx.shell, &loaded, &file, point, &refusal) && focus_editor {
                cx.shell.request_focus(FocusTarget::DocumentEditor);
            }
        }));
        // A full inbox leaves the result waiting for a later turn.
        if posted.is_err() {
            *self.opening.borrow_mut() = Some(jump);
        }
    }
}

fn is_active(shell: &Shell, id: DocumentId) -> bool {
    shell
        .active_document()
        .is_some_and(|document| document.id == id)
}

fn source_document<'a>(shell: &'a Shell, file: &Path) -> Option<&'a retrowork_platform::Document> {
    shell.documents().iter().find(|document| {
        document.kind.as_str() == retrowork_editor::DOCUMENT_SOURCE
            && document.backing_file() == Some(file)
    })
}

/// The editor's most recent navigation request for this file, also during loading.
fn source_reveal(shell: &Shell, file: &Path) -> Option<Reveal> {
    let document = source_document(shell, file)?;
    match document.provider.content(shell) {
        ViewContent::Source(source) => source.reveal,
        _ => None,
    }
}

/// A server location bound to the text that supplied its coordinates.
pub struct SourceLocation(Found);

impl SourceLocation {
    /// Binds UTF-16 coordinates to the source text, with CRLF normalized to LF.
    /// An open document must match the digest before its revision can be used.
    pub fn from_digest(
        shell: &Shell,
        file: PathBuf,
        position: Position,
        digest: String,
    ) -> Option<Self> {
        let seen = if let Some((id, session)) = crate::found::open_session(shell, &file) {
            if found::normalized_digest(&session.text()) != digest {
                return None;
            }
            Seen::Open(id, session.revision())
        } else {
            Seen::Normalized(digest)
        };
        Some(Self(Found {
            name: String::new(),
            kind: String::new(),
            file,
            position,
            encoding: Encoding::Utf16,
            seen,
        }))
    }
}

/// Reads adapter destinations using the navigation file worker.
pub struct SourceReader {
    files: FileWorker,
    inbox: Inbox,
}

impl SourceReader {
    /// Creates a reader that wakes the platform when a batch is ready.
    pub fn new(inbox: Inbox) -> Self {
        Self {
            files: FileWorker::from_disk(),
            inbox,
        }
    }

    /// Captures the open revision or queues a disk fingerprint for the destination.
    /// Submitting a batch replaces any batch still waiting.
    pub fn read(
        &self,
        shell: &Shell,
        file: PathBuf,
        has_text: impl Fn(DocumentId, u64) -> bool,
    ) -> std::io::Result<SourceRead> {
        let open = shell
            .documents()
            .iter()
            .filter_map(|document| {
                let session = document.provider.analysis_session()?;
                let path = session.backing_path()?;
                let revision = session.revision();
                session.status().dirty.then(|| {
                    let seen = if has_text(document.id, revision) {
                        Seen::Open(document.id, revision)
                    } else {
                        Seen::Unknown
                    };
                    (path, seen)
                })
            })
            .collect();
        let result = Arc::new(Mutex::new(None));
        let delivery = result.clone();
        let inbox = self.inbox.clone();
        self.files.submit(vec![file], move |looks| {
            *delivery.lock().unwrap() = Some(SourceSnapshots { looks, open });
            let _ = inbox.post_blocking(Box::new(|_| {}));
        })?;
        Ok(SourceRead(result))
    }
}

/// A batch whose fingerprints are being read.
pub struct SourceRead(Arc<Mutex<Option<SourceSnapshots>>>);

impl SourceRead {
    /// Takes the finished snapshot once, or returns none while the read is pending.
    pub fn take(&self) -> Option<SourceSnapshots> {
        self.0.lock().unwrap().take()
    }
}

/// Source identities and text fingerprints captured for a batch of results.
#[derive(Default)]
pub struct SourceSnapshots {
    looks: Looks,
    open: OpenDocuments,
}

impl SourceSnapshots {
    /// Whether the destination has already been captured for this result.
    pub fn contains(&self, file: &Path) -> bool {
        self.looks.contains_key(file)
    }

    /// Adds the fingerprints and open revisions from a completed read.
    pub fn extend(&mut self, other: Self) {
        self.looks.extend(other.looks);
        self.open.extend(other.open);
    }

    /// Binds a server position to its captured source text.
    pub fn location(
        &self,
        file: &Path,
        position: Position,
        encoding: Encoding,
    ) -> Option<SourceLocation> {
        let looked = self.looks.get(file)?;
        let seen = self
            .open
            .get(&looked.identity)
            .cloned()
            .unwrap_or_else(|| Seen::Closed(looked.digest.clone()));
        Some(SourceLocation(Found {
            name: String::new(),
            kind: String::new(),
            file: looked.identity.clone(),
            position,
            encoding,
            seen,
        }))
    }
}

/// Moves the cursor to `point` in the document that loaded `file`, if that
/// document still shows the text `point` was counted in; otherwise shows
/// `refusal`. Never opens `file` again.
fn reveal(
    shell: &mut Shell,
    loaded: &Loaded,
    file: &Path,
    point: Option<TextPoint>,
    refusal: &str,
) -> bool {
    match point {
        Some(point) if loaded.is_current(shell, file) => {
            retrowork_editor::reveal_source(shell, file, point);
            true
        }
        _ => {
            shell.set_status(refusal);
            false
        }
    }
}

/// Why a result does not open.
fn outdated(found: &Found, query: Query) -> String {
    format!(
        "This result does not reflect the current text of {}; run {} again",
        file_name(&found.file),
        query.title()
    )
}

/// Why the source search must be run again before opening its results.
fn outdated_search(query: Query) -> String {
    format!("The search is outdated. Run {} again.", query.title())
}

/// Lists the latest results; selecting one opens its place.
pub(crate) struct LocationsView(pub(crate) Rc<Navigation>);

impl ViewProvider for LocationsView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let results = self.0.results.borrow();
        let current = results
            .source
            .as_ref()
            .is_none_or(|answer| answer.is_current(&self.0.servers, shell));
        let rows: Vec<TableRow> = (results.found.iter())
            .map(|found| {
                let mut location = found.location(shell, &results.base);
                let tone = if current && found.is_current(shell) {
                    Tone::Normal
                } else {
                    location.push_str(" (outdated)");
                    Tone::Muted
                };
                TableRow {
                    kind: None,
                    cells: vec![found.name.clone(), found.kind.clone(), location],
                    tone,
                }
            })
            .collect();
        let column = |title: &str, width: Option<f32>| TableColumn {
            title: title.into(),
            width,
        };
        ViewContent::Table(TableModel {
            columns: vec![
                column("Symbol", Some(220.)),
                column("Kind", Some(110.)),
                column("Location", None),
            ],
            rows: Rc::new(rows),
            selected: results.selected,
            filter: self
                .0
                .workspace
                .borrow()
                .as_ref()
                .map(|search| FilterModel {
                    text: search.text.clone(),
                    placeholder: "Symbol name · Enter opens selected result".into(),
                }),
            summary: if results.query.is_none() {
                "Use Go to Definition, Find References or Document Symbols on a source file.".into()
            } else {
                results.summary.clone()
            },
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let row = match event {
            ViewEvent::FilterChanged(text) => return self.0.search_workspace(text, cx),
            ViewEvent::InputSubmitted(text) => {
                if self
                    .0
                    .workspace
                    .borrow()
                    .as_ref()
                    .is_none_or(|search| search.text != text)
                {
                    return Ok(());
                }
                let Some(row) = self.0.results.borrow().selected else {
                    return Ok(());
                };
                row
            }
            ViewEvent::RowSelect(row) => row,
            _ => return Ok(()),
        };
        let mut results = self.0.results.borrow_mut();
        let Some(found) = results.found.get(row).cloned() else {
            return Ok(());
        };
        self.0.cancel_jump();
        results.selected = Some(row);
        let query = results.query.unwrap_or(Query::References);
        let source = results.source.clone();
        drop(results);
        if source
            .as_ref()
            .is_some_and(|answer| !answer.is_current(&self.0.servers, cx.shell))
        {
            return Err(CommandError::failed(outdated_search(query)));
        }
        if !found.is_current(cx.shell) {
            return Err(CommandError::failed(outdated(&found, query)));
        }
        self.0.open(
            &found,
            outdated(&found, query),
            source,
            query == Query::Definition,
            cx.shell,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Instant};

    use retrowork_editor::{COMMAND_SAVE_AS, DOCUMENT_SOURCE, EditorModule};
    use retrowork_platform::document_file;
    use retrowork_platform::{
        CommandId, DocumentKind, Platform, ViewTarget, document_session::SourceEvent,
    };
    use ropey::Rope;
    use serde_json::json;

    use super::*;
    use crate::{
        files::{Look, Looked, tests::Controlled},
        found::open_session,
    };

    const REFUSAL: &str = "refused";

    fn settle(platform: &mut Platform, what: &str, done: impl Fn(&Platform) -> bool) {
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        while !done(platform) {
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            platform.wait(std::time::Duration::from_millis(20));
            platform.pump();
        }
    }

    /// A platform with `lib.rs` open and loaded, and the file.
    fn loaded_file() -> (tempfile::TempDir, PathBuf, Platform, Loaded) {
        let directory = tempfile::tempdir().unwrap();
        let file = fs::canonicalize(directory.path()).unwrap().join("lib.rs");
        fs::write(&file, "pub fn greet() {}\n").unwrap();
        let mut platform = Platform::builder().module(EditorModule).build();
        platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            file.display().to_string(),
        );
        platform.flush_requests().unwrap();
        settle(&mut platform, "the file loads", |platform| {
            Loaded::find(platform.shell(), &file).is_some()
        });
        let loaded = Loaded::find(platform.shell(), &file).unwrap();
        (directory, file, platform, loaded)
    }

    /// Where the open document of `file` was last asked to move its cursor.
    fn revealed(platform: &Platform) -> Option<TextPoint> {
        let document = platform.shell().active_document()?;
        match document.provider.content(platform.shell()) {
            ViewContent::Source(source) => source.reveal.map(|reveal| reveal.point),
            _ => None,
        }
    }

    /// Delivers a queued cursor move the way the next turn does, and
    /// returns the status it left.
    fn deliver(platform: &mut Platform, loaded: &Loaded, file: &Path) -> String {
        let point = Some(TextPoint::new(1, 8));
        reveal(platform.shell_mut(), loaded, file, point, REFUSAL);
        let status = platform.shell().status().to_owned();
        // Requests the move made take effect after the turn.
        platform.flush_requests().unwrap();
        status
    }

    /// The origin `main.rs` open in a window with the Language Servers
    /// module, and a closed `lib.rs` beside it.
    fn origin_and_target() -> (tempfile::TempDir, Platform, DocumentId, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(directory.path()).unwrap();
        let (main, lib) = (folder.join("main.rs"), folder.join("lib.rs"));
        fs::write(&main, "fn main() { greet(); }\n").unwrap();
        fs::write(&lib, "pub fn greet() {}\n").unwrap();
        let mut platform = Platform::builder()
            .module(EditorModule)
            .module(crate::LanguageServerModule)
            .build();
        platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            main.display().to_string(),
        );
        platform.flush_requests().unwrap();
        settle(&mut platform, "the origin loads", |platform| {
            open_session(platform.shell(), &main).is_some()
        });
        let id = platform.shell().active_document().unwrap().id;
        (directory, platform, id, main, lib)
    }

    /// The document snapshot that supplied a result before the file was opened.
    fn closed_location(file: &Path) -> SourceLocation {
        let text = Rope::from_str(&fs::read_to_string(file).unwrap());
        SourceLocation(Found {
            name: String::new(),
            kind: String::new(),
            file: file.to_owned(),
            seen: Seen::Closed(Some(document_file::digest(&text))),
            position: Position::new(0, 7),
            encoding: Encoding::Utf16,
        })
    }

    #[test]
    fn adapter_location_rejects_changed_text_after_the_file_loads() {
        let (_directory, mut platform, _, _, lib) = origin_and_target();
        let location = closed_location(&lib);
        let navigation = platform.services().get::<Navigation>().unwrap();
        navigation.open_location(&location, lib.parent().unwrap(), platform.shell_mut());
        assert!(navigation.opening.borrow().is_some());
        fs::write(&lib, "// added above the result\npub fn greet() {}\n").unwrap();
        platform.flush_requests().unwrap();
        settle(
            &mut platform,
            "the stale destination is refused",
            |platform| {
                platform
                    .shell()
                    .status()
                    .contains("does not reflect the current text")
            },
        );
        assert_eq!(revealed(&platform), None);
    }

    #[test]
    fn later_search_and_reveal_supersede_pending_adapter_locations() {
        for jump in [
            retrowork_editor::open_search_match,
            retrowork_editor::reveal_source,
        ] {
            let (_directory, mut platform, _, _, lib) = origin_and_target();
            let location = closed_location(&lib);
            let navigation = platform.services().get::<Navigation>().unwrap();
            navigation.open_location(&location, lib.parent().unwrap(), platform.shell_mut());
            assert!(navigation.opening.borrow().is_some());
            let point = TextPoint::new(1, 2);
            jump(platform.shell_mut(), &lib, point);
            platform.flush_requests().unwrap();
            settle(
                &mut platform,
                "the load finished and obsolete jump was dropped",
                |platform| {
                    Loaded::find(platform.shell(), &lib).is_some()
                        && navigation.opening.borrow().is_none()
                },
            );
            platform.pump();
            assert_eq!(revealed(&platform), Some(point));
        }
    }

    #[test]
    fn closing_the_pending_target_expires_an_adapter_jump() {
        let (_directory, mut platform, _, _, lib) = origin_and_target();
        let location = closed_location(&lib);
        let original = fs::read(&lib).unwrap();
        fs::remove_file(&lib).unwrap();
        let navigation = platform.services().get::<Navigation>().unwrap();
        navigation.open_location(&location, lib.parent().unwrap(), platform.shell_mut());
        platform.flush_requests().unwrap();
        let id = source_document(platform.shell(), &lib).unwrap().id;
        assert_eq!(
            navigation.opening.borrow().as_ref().unwrap().document,
            Some(id)
        );

        platform.close_document(id);
        assert!(navigation.opening.borrow().is_none());
        fs::write(&lib, original).unwrap();
        platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            lib.display().to_string(),
        );
        platform.flush_requests().unwrap();
        settle(&mut platform, "the new source tab loads", |p| {
            Loaded::find(p.shell(), &lib).is_some()
        });
        platform.pump();
        assert_ne!(source_document(platform.shell(), &lib).unwrap().id, id);
        assert_eq!(revealed(&platform), None);
    }

    /// Delivers an answer the way the digest worker does once it has read
    /// the closed `lib.rs`.
    fn deliver_answer(
        platform: &mut Platform,
        query: Query,
        id: DocumentId,
        main: &Path,
        lib: &Path,
        revision: u64,
    ) {
        let navigation = platform.services().get::<Navigation>().unwrap();
        let serial = navigation.serial.get() + 1;
        navigation.serial.set(serial);
        let answer = Answer {
            serial,
            query,
            subject: "greet".into(),
            document: id,
            origin: main.to_path_buf(),
            revision,
            generation: None,
            root: main.parent().unwrap().to_path_buf(),
            encoding: Encoding::Utf16,
        };
        let text = Rope::from_str(&fs::read_to_string(lib).unwrap());
        let places = vec![Place {
            name: "greet".into(),
            kind: "definition".into(),
            path: lib.to_path_buf(),
            start: Position::new(0, 7),
        }];
        let looked = Looked {
            identity: lib.to_path_buf(),
            digest: Some(document_file::digest(&text)),
        };
        let looks = Looks::from([(lib.to_path_buf(), looked)]);
        platform
            .services()
            .inbox()
            .try_post(Box::new(move |cx| {
                let navigation = cx.services.get::<Navigation>().unwrap();
                navigation.show(answer, places, &looks, &OpenDocuments::new(), cx);
            }))
            .unwrap();
        platform.pump();
    }

    /// The Language Servers module with a controlled way of looking at
    /// result files.
    struct ControlledFiles(Look);

    impl retrowork_platform::Module for ControlledFiles {
        fn manifest(&self) -> retrowork_platform::ModuleManifest {
            crate::LanguageServerModule.manifest()
        }

        fn activate(
            &self,
            cx: &mut retrowork_platform::ActivationContext<'_>,
        ) -> Result<(), retrowork_platform::ActivationError> {
            crate::activate(cx, FileWorker::new(Arc::clone(&self.0)))
        }
    }

    /// `main.rs` open with a controlled file worker, and its revision.
    fn controlled_origin(folder: &Path) -> (Platform, Controlled, DocumentId, u64) {
        let main = folder.join("main.rs");
        fs::write(&main, "fn main() { greet(); }\n").unwrap();
        let (controlled, look) = Controlled::new();
        let mut platform = Platform::builder()
            .module(EditorModule)
            .module(ControlledFiles(look))
            .build();
        assert!(platform.modules().iter().all(|module| module.is_active()));
        platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            main.display().to_string(),
        );
        platform.flush_requests().unwrap();
        settle(&mut platform, "the origin loads", |platform| {
            open_session(platform.shell(), &main).is_some()
        });
        let (id, session) = open_session(platform.shell(), &main).unwrap();
        (platform, controlled, id, session.revision())
    }

    /// Starts a search for `query` in `main.rs` and hands its answer
    /// `value` to the module, as the server's reply does.
    fn answer_with(
        platform: &mut Platform,
        query: Query,
        id: DocumentId,
        revision: u64,
        value: Value,
    ) {
        let navigation = platform.services().get::<Navigation>().unwrap();
        let session = platform.shell().document(id).unwrap().provider.session();
        let origin = session.unwrap().path();
        let answer = Answer {
            serial: navigation.begin_search(),
            query,
            subject: "greet".into(),
            document: id,
            root: origin.parent().unwrap().to_path_buf(),
            origin,
            revision,
            generation: None,
            encoding: Encoding::Utf16,
        };
        platform
            .services()
            .inbox()
            .try_post(Box::new(move |cx| {
                let navigation = cx.services.get::<Navigation>().unwrap();
                let open = answer.open_documents(&navigation.servers, cx.shell);
                navigation.answer(
                    answer,
                    open,
                    Ok(crate::servers::Answered {
                        value,
                        loading: None,
                    }),
                    cx,
                );
            }))
            .unwrap();
        platform.pump();
    }

    fn location(file: &Path, line: u32, character: u32) -> Value {
        json!({
            "uri": format!("file://{}", file.display()),
            "range": {
                "start": { "line": line, "character": character },
                "end": { "line": line, "character": character + 1 },
            },
        })
    }

    #[test]
    fn a_slow_look_at_a_linked_file_keeps_the_ui_responsive_and_ends_at_its_place() {
        let directory = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(directory.path()).unwrap();
        let (mut platform, controlled, id, revision) = controlled_origin(&folder);
        let lib = folder.join("lib.rs");
        let line = "pub const ROCKET: &str = \"🚀\"; pub fn greet() {}";
        fs::write(&lib, format!("{line}\n")).unwrap();
        let link = folder.join("link.rs");
        std::os::unix::fs::symlink(&lib, &link).unwrap();
        let before = &line[..line.find("greet").unwrap()];
        let units = before.encode_utf16().count() as u32;
        // The front end reports where the user is.
        let left = TextPoint::new(1, 1);
        platform.shell_mut().set_cursor(id, left);

        answer_with(
            &mut platform,
            Query::Definition,
            id,
            revision,
            location(&link, 0, units),
        );
        controlled.wait_for_looks(1);
        // The UI goes on while the worker looks at the link.
        platform
            .shell()
            .output()
            .append("Before clearing", Tone::Normal);
        platform
            .execute(
                &CommandId::literal(retrowork_platform::core::COMMAND_CLEAR_OUTPUT),
                None,
            )
            .unwrap();
        assert_eq!(platform.shell().status(), "Output cleared");
        assert_eq!(platform.shell().documents().len(), 1, "nothing opened yet");

        controlled.release();
        let place = TextPoint::new(1, before.chars().count() + 1);
        settle(&mut platform, "the linked file is revealed", |platform| {
            open_session(platform.shell(), &lib).is_some() && revealed(platform) == Some(place)
        });
        let active = platform.shell().active_document().unwrap();
        assert_eq!(active.resource, lib.display().to_string());
        assert_eq!(controlled.looks(), [link]);

        // The file was opened first and revealed later: one jump, one way back.
        let back = CommandId::literal(retrowork_editor::COMMAND_BACK);
        platform.execute(&back, None).unwrap();
        assert_eq!(platform.shell().active_document().unwrap().id, id);
        assert!(platform.command_disabled_reason(&back, None).is_some());
    }

    #[test]
    fn each_result_selected_in_one_closed_file_can_be_returned_to() {
        let directory = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(directory.path()).unwrap();
        let (mut platform, controlled, id, revision) = controlled_origin(&folder);
        let lib = folder.join("lib.rs");
        fs::write(&lib, "greet();\n".repeat(40)).unwrap();
        platform.shell_mut().set_cursor(id, TextPoint::default());
        let references = json!([location(&lib, 1, 0), location(&lib, 29, 0)]);
        answer_with(&mut platform, Query::References, id, revision, references);
        controlled.wait_for_looks(1);
        controlled.release();
        settle(&mut platform, "the references are listed", |platform| {
            rows(platform) == 2
        });
        let select = |platform: &mut Platform, row| {
            let view = ViewTarget::View(ViewId::literal(VIEW_LOCATIONS));
            platform
                .view_event(&view, ViewEvent::RowSelect(row))
                .unwrap();
        };
        let (first, second) = (TextPoint::new(2, 1), TextPoint::new(30, 1));

        // The front end reports each cursor it is asked to show.
        select(&mut platform, 0);
        settle(
            &mut platform,
            "the first reference is revealed",
            |platform| revealed(platform) == Some(first),
        );
        let target = platform.shell().active_document().unwrap().id;
        platform.shell_mut().set_cursor(target, first);
        select(&mut platform, 1);
        settle(
            &mut platform,
            "the second reference is revealed",
            |platform| revealed(platform) == Some(second),
        );
        platform.shell_mut().set_cursor(target, second);

        let back = CommandId::literal(retrowork_editor::COMMAND_BACK);
        platform.execute(&back, None).unwrap();
        assert_eq!(platform.shell().active_document().unwrap().id, target);
        assert_eq!(revealed(&platform), Some(first));
        platform.shell_mut().set_cursor(target, first);
        platform.execute(&back, None).unwrap();
        assert_eq!(platform.shell().active_document().unwrap().id, id);
        assert!(platform.command_disabled_reason(&back, None).is_some());

        // Saved with other text, the file no longer matches the results.
        platform.activate_document(target);
        platform
            .view_event(
                &ViewTarget::Document(target),
                SourceEvent::Edited("// changed\n".into()).into(),
            )
            .unwrap();
        platform
            .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
            .unwrap();
        settle(&mut platform, "the target is saved", |platform| {
            let status = open_session(platform.shell(), &lib).unwrap().1.status();
            !status.dirty && !status.saving
        });
        platform.activate_document(id);
        select(&mut platform, 1);
        assert_eq!(
            platform.shell().status(),
            "This result does not reflect the current text of lib.rs; run Find References again"
        );
        assert_eq!(platform.shell().active_document().unwrap().id, id);
        platform.activate_document(target);
        assert_eq!(revealed(&platform), Some(first), "the cursor did not move");
        assert!(platform.command_disabled_reason(&back, None).is_some());
    }

    #[test]
    fn an_open_target_edited_and_saved_while_its_path_resolves_is_not_revealed() {
        let directory = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(directory.path()).unwrap();
        let (mut platform, controlled, id, revision) = controlled_origin(&folder);
        let lib = folder.join("lib.rs");
        fs::write(&lib, "pub fn greet() {}\n").unwrap();
        platform.shell_mut().open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            lib.display().to_string(),
        );
        platform.flush_requests().unwrap();
        settle(&mut platform, "the target loads", |platform| {
            open_session(platform.shell(), &lib).is_some()
        });
        let (target, _) = open_session(platform.shell(), &lib).unwrap();
        let reveal = |platform: &Platform| match platform.document_content(target) {
            Some(ViewContent::Source(source)) => source.reveal,
            _ => None,
        };

        // Unchanged, the open target is revealed at the definition.
        platform.activate_document(id);
        answer_with(
            &mut platform,
            Query::Definition,
            id,
            revision,
            location(&lib, 0, 7),
        );
        controlled.wait_for_looks(1);
        controlled.release();
        settle(&mut platform, "the definition is revealed", |platform| {
            reveal(platform).is_some()
        });
        assert_eq!(platform.shell().active_document().unwrap().id, target);
        assert_eq!(reveal(&platform).unwrap().point, TextPoint::new(1, 8));
        let shown = reveal(&platform);

        // A line is inserted above the definition and saved while the
        // worker resolves the path; the answer still names line 1.
        platform.activate_document(id);
        answer_with(
            &mut platform,
            Query::Definition,
            id,
            revision,
            location(&lib, 0, 7),
        );
        controlled.wait_for_looks(2);
        platform.activate_document(target);
        platform
            .view_event(
                &ViewTarget::Document(target),
                SourceEvent::Edited("// moved down\npub fn greet() {}\n".into()).into(),
            )
            .unwrap();
        platform
            .execute(&CommandId::literal(retrowork_editor::COMMAND_SAVE), None)
            .unwrap();
        settle(&mut platform, "the target is saved", |platform| {
            let status = open_session(platform.shell(), &lib).unwrap().1.status();
            !status.dirty && !status.saving
        });
        platform.activate_document(id);
        controlled.release();
        settle(
            &mut platform,
            "the stale definition is refused",
            |platform| {
                platform.shell().status()
                    == "This result does not reflect the current text of lib.rs; run Go to Definition again"
            },
        );
        assert_eq!(rows(&platform), 0);
        assert_eq!(reveal(&platform), shown, "the cursor did not move");
        assert_eq!(platform.shell().active_document().unwrap().id, id);
    }

    #[test]
    fn a_new_search_stops_looking_at_the_files_of_the_previous_one() {
        let directory = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(directory.path()).unwrap();
        let (mut platform, controlled, id, revision) = controlled_origin(&folder);
        let (first, second) = (folder.join("a.rs"), folder.join("b.rs"));
        fs::write(&first, "fn a() { greet(); }\n").unwrap();
        fs::write(&second, "fn b() { greet(); }\n").unwrap();
        let references = json!([location(&first, 0, 9), location(&second, 0, 9)]);
        answer_with(&mut platform, Query::References, id, revision, references);
        controlled.wait_for_looks(1);

        // Document symbols of the open file name only that file.
        let symbols = json!([{
            "name": "main",
            "kind": 12,
            "range": location(&first, 0, 0)["range"],
            "selectionRange": location(&first, 0, 3)["range"],
        }]);
        answer_with(&mut platform, Query::Symbols, id, revision, symbols);
        controlled.release();
        controlled.wait_for_looks(2);
        controlled.release();
        settle(&mut platform, "the symbols are listed", |platform| {
            rows(platform) == 1
        });
        let main = folder.join("main.rs");
        assert_eq!(
            controlled.looks(),
            [first, main],
            "the second reference was never read"
        );
        // Nothing of the references search arrives later.
        for _ in 0..10 {
            platform.wait(std::time::Duration::from_millis(10));
            platform.pump();
        }
        match platform.view_content(&ViewId::literal(VIEW_LOCATIONS)) {
            Some(ViewContent::Table(table)) => {
                assert_eq!(table.summary, "1 symbol in `greet`");
                assert_eq!(table.rows[0].cells[0], "main");
            }
            other => panic!("not a table: {other:?}"),
        }
    }

    fn rows(platform: &Platform) -> usize {
        match platform.view_content(&ViewId::literal(VIEW_LOCATIONS)) {
            Some(ViewContent::Table(table)) => table.rows.len(),
            other => panic!("not a table: {other:?}"),
        }
    }

    #[test]
    fn results_read_while_the_origin_changed_are_not_shown() {
        let refused = "the document changed before the language server answered";
        let (_directory, mut platform, id, main, lib) = origin_and_target();
        let revision = open_session(platform.shell(), &main).unwrap().1.revision();
        deliver_answer(&mut platform, Query::Definition, id, &main, &lib, revision);
        settle(&mut platform, "the definition is revealed", |platform| {
            open_session(platform.shell(), &lib).is_some()
                && revealed(platform) == Some(TextPoint::new(1, 8))
        });

        // Edited while the worker read `lib.rs`.
        let (_directory, mut platform, id, main, lib) = origin_and_target();
        let revision = open_session(platform.shell(), &main).unwrap().1.revision();
        platform
            .view_event(
                &ViewTarget::Document(id),
                SourceEvent::Edited("fn main() {}\n".into()).into(),
            )
            .unwrap();
        deliver_answer(&mut platform, Query::Definition, id, &main, &lib, revision);
        deliver_answer(&mut platform, Query::References, id, &main, &lib, revision);
        assert!(
            platform.shell().status().ends_with(refused),
            "{}",
            platform.shell().status()
        );
        assert_eq!(platform.shell().documents().len(), 1, "no target opens");
        assert_eq!(rows(&platform), 0, "no obsolete rows");

        // Saved under another name.
        let (_directory, mut platform, id, main, lib) = origin_and_target();
        let revision = open_session(platform.shell(), &main).unwrap().1.revision();
        let renamed = main.with_file_name("renamed.rs");
        platform
            .execute(
                &CommandId::literal(COMMAND_SAVE_AS),
                Some(&json!({ "path": renamed })),
            )
            .unwrap();
        settle(&mut platform, "the origin is renamed", |platform| {
            open_session(platform.shell(), &renamed).is_some()
        });
        deliver_answer(&mut platform, Query::Definition, id, &main, &lib, revision);
        assert!(platform.shell().status().ends_with(refused));
        assert_eq!(platform.shell().documents().len(), 1, "no target opens");

        // Closed.
        let (_directory, mut platform, id, main, lib) = origin_and_target();
        let revision = open_session(platform.shell(), &main).unwrap().1.revision();
        platform.close_document(id);
        deliver_answer(&mut platform, Query::Definition, id, &main, &lib, revision);
        assert!(platform.shell().status().ends_with(refused));
        assert!(platform.shell().documents().is_empty(), "no target opens");
    }

    #[test]
    fn a_queued_cursor_move_reaches_only_the_unchanged_document() {
        let (_directory, file, mut platform, loaded) = loaded_file();
        assert_ne!(deliver(&mut platform, &loaded, &file), REFUSAL);
        assert_eq!(revealed(&platform), Some(TextPoint::new(1, 8)));

        let (_directory, file, mut platform, loaded) = loaded_file();
        let id = platform.shell().active_document().unwrap().id;
        platform
            .view_event(
                &ViewTarget::Document(id),
                SourceEvent::Edited("pub fn moved() {}\n".into()).into(),
            )
            .unwrap();
        assert_eq!(deliver(&mut platform, &loaded, &file), REFUSAL, "edited");
        assert_eq!(revealed(&platform), None);

        let (_directory, file, mut platform, loaded) = loaded_file();
        let id = platform.shell().active_document().unwrap().id;
        platform.close_document(id);
        assert_eq!(deliver(&mut platform, &loaded, &file), REFUSAL, "closed");
        assert!(
            platform.shell().documents().is_empty(),
            "the file stays closed"
        );

        let (_directory, file, mut platform, loaded) = loaded_file();
        let renamed = file.with_file_name("renamed.rs");
        platform
            .execute(
                &CommandId::literal(COMMAND_SAVE_AS),
                Some(&json!({ "path": renamed })),
            )
            .unwrap();
        settle(
            &mut platform,
            "the file is saved under the new name",
            |platform| open_session(platform.shell(), &renamed).is_some(),
        );
        assert_eq!(deliver(&mut platform, &loaded, &file), REFUSAL, "renamed");
        assert_eq!(
            platform.shell().documents().len(),
            1,
            "the old name stays closed"
        );
        assert_eq!(revealed(&platform), None);
    }

    #[test]
    fn summaries_name_the_subject_and_the_count() {
        assert_eq!(
            Query::References.summary(0, "x"),
            "No references to `x` found"
        );
        assert_eq!(Query::Definition.summary(1, "x"), "1 definition of `x`");
        assert_eq!(
            Query::Symbols.summary(3, "main.rs"),
            "3 symbols in `main.rs`"
        );
    }
}
