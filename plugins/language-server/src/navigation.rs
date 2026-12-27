//! Cursor navigation with its list of references, and the search for symbols.
//!
//! One search runs at a time; a new one withdraws the one still waiting. An
//! answer for text that changed meanwhile is refused by
//! [`LanguageServers::request`]. The worker reads the lines that the answer
//! names, from the text that the server had: the one of an open document when it
//! was asked, or else the file. From then on the list follows the edits (see
//! [`retrowork_editor::found`]), so every result leads to its line.

mod symbol_search;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
};

use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyIncomingCallsParams, CallHierarchyItem,
    CallHierarchyOutgoingCall, CallHierarchyOutgoingCallsParams, CallHierarchyPrepareParams,
    GotoDefinitionParams, GotoDefinitionResponse, Location, OneOf, Position, Range,
    ReferenceContext, ReferenceParams, TextDocumentIdentifier, TextDocumentPositionParams, Uri,
    WorkspaceSymbolParams, WorkspaceSymbolResponse,
    request::{
        CallHierarchyIncomingCalls, CallHierarchyOutgoingCalls, CallHierarchyPrepare,
        GotoDeclaration, GotoDefinition, GotoImplementation, GotoTypeDefinition, References,
        Request as _, WorkspaceSymbolRequest,
    },
};
use retrowork_editor::found::{FoundFile, FoundLine, FoundList, FoundLists, SeenText};
use retrowork_platform::{
    BarModel, CodeMark, CommandContext, CommandError, DocumentId, DocumentObserver as _,
    FocusTarget, Followed, NameKind, RowKind, Shell, TextPoint, Tone, TreeModel, ViewContent,
    ViewEvent, ViewId, ViewProvider, document_session::DocumentSession,
};
use ropey::{LineType, Rope};
use serde_json::Value;

use crate::{
    LanguageServers, RequestError, RequestHandle, VIEW_LOCATIONS,
    files::{FileWorker, Looked},
    outline::name_kind,
    servers::{file_name, path_of},
    symbols,
    text::{self, Encoding},
};

use symbol_search::SymbolSearch;
pub(crate) use symbol_search::SymbolsView;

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
            Self::WorkspaceSymbols => "Go to Symbol",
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
            Self::CallHierarchy => ("call", "calls", "to or from"),
            Self::WorkspaceSymbols => ("symbol", "symbols", "matching"),
            Self::References => ("reference", "references", "to"),
            Self::Symbols => ("symbol", "symbols", "in"),
        };
        let about = if subject.is_empty() {
            String::new()
        } else {
            format!(" {relation} `{subject}`")
        };
        match count {
            0 if about.is_empty() => format!("No {many} found at the caret"),
            0 => format!("No {many}{about} found"),
            1 => format!("1 {one}{about}"),
            MAX_RESULTS => format!("The first {count} {many}{about}"),
            count => format!("{count} {many}{about}"),
        }
    }
}

/// The searches of the application and their latest results.
pub struct Navigation {
    servers: Rc<LanguageServers>,
    pending: RefCell<Option<RequestHandle>>,
    /// Numbers searches, so the answer of a superseded one is not shown.
    serial: Cell<u64>,
    /// What was found last.
    list: FoundList,
    /// What the list is about; empty before the first search.
    summary: RefCell<String>,
    lists: Rc<FoundLists>,
    symbols: RefCell<Option<SymbolSearch>>,
    /// Reads the lines of the latest answer.
    files: FileWorker,
}

impl Navigation {
    /// Searches through `servers`. `files` reads the lines of the answers.
    pub(crate) fn new(
        servers: Rc<LanguageServers>,
        lists: Rc<FoundLists>,
        files: FileWorker,
    ) -> Self {
        Self {
            servers,
            pending: RefCell::default(),
            serial: Cell::new(0),
            list: lists.list(),
            summary: RefCell::default(),
            lists,
            symbols: RefCell::default(),
            files,
        }
    }

    /// Why this search cannot run now, for command availability.
    pub(crate) fn available(&self, shell: &Shell, query: Query) -> Result<(), String> {
        match query {
            Query::WorkspaceSymbols => self.can_find_symbols(shell),
            _ => available(&self.servers, shell, query.method()),
        }
    }

    /// Whether this search could work in the active document once its server is ready.
    pub(crate) fn is_served(&self, shell: &Shell, query: Query) -> bool {
        served(&self.servers, shell, query.method()).is_ok()
    }

    /// Cancels the pending request and file reads before replacing their results.
    fn begin_search(&self) -> u64 {
        if let Some(previous) = self.pending.take() {
            self.servers.cancel(&previous);
        }
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        self.files.cancel();
        serial
    }

    /// Starts a search from the cursor or a supplied definition position. The
    /// search for symbols opens its list.
    pub(crate) fn search(
        self: &Rc<Self>,
        query: Query,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if query == Query::WorkspaceSymbols {
            return self.choose_symbol(cx);
        }
        let (document, session) = active_session(cx.shell)?;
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
            row: point.line - 1,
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
        if query != Query::WorkspaceSymbols {
            cx.shell.set_status(status);
        }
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

    /// Reports an error. The list of symbols shows its own.
    fn report(&self, query: Query, error: &str, cx: &mut CommandContext<'_>) {
        if query == Query::WorkspaceSymbols {
            if let Some(symbols) = self.symbols.borrow_mut().as_mut() {
                symbols.fail(error.to_owned());
            }
            return;
        }
        let message = format!("{}: {error}", query.title());
        cx.shell.output().append(&message, Tone::Warning);
        cx.shell.set_status(message);
    }

    /// Has the worker read the lines of the results, and then shows them. The
    /// list of symbols needs no lines.
    fn read_results(
        &self,
        answer: Answer,
        open: OpenDocuments,
        places: Result<Vec<Place>, String>,
        cx: &mut CommandContext<'_>,
    ) {
        match places {
            Err(error) => self.report(answer.query, &error, cx),
            Ok(places) if answer.query == Query::WorkspaceSymbols => {
                self.show_symbols(answer, open, places, cx);
            }
            Ok(places) => self.read_lines(answer, open, places, cx),
        }
    }

    fn read_lines(
        &self,
        answer: Answer,
        open: OpenDocuments,
        places: Vec<Place>,
        cx: &mut CommandContext<'_>,
    ) {
        let query = answer.query;
        let (encoding, inbox) = (answer.encoding, cx.services.inbox());
        let submitted = self.files.submit(
            by_file(places),
            move |places, looked| read_file(places, looked, &open, encoding),
            move |mut files| {
                answer.arrange(&mut files);
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    if let Some(navigation) = cx.services.get::<Navigation>() {
                        navigation.show(&answer, files, cx);
                    }
                }));
            },
        );
        if let Err(error) = submitted {
            let error = format!("cannot read the files of the results: {error}");
            self.report(query, &error, cx);
        }
    }

    /// Goes to a single definition, or lists what was found. Nothing is shown if
    /// the document asked about was edited, saved under another name or closed
    /// while the lines were read.
    fn show(&self, answer: &Answer, mut files: Vec<FoundFile>, cx: &mut CommandContext<'_>) {
        if answer.serial != self.serial.get() {
            return;
        }
        let query = answer.query;
        let is_symbol = query == Query::WorkspaceSymbols;
        if !is_symbol && !answer.is_current(&self.servers, cx.shell) {
            self.report(query, &RequestError::Outdated.to_string(), cx);
            return;
        }
        let is_jump = matches!(
            query,
            Query::Definition | Query::Declaration | Query::TypeDefinition | Query::Implementations
        );
        if (is_symbol || is_jump)
            && let [file] = files.as_slice()
            && file.lines.len() == 1
        {
            cx.shell.set_status("");
            self.lists.jump(files.remove(0), cx.shell);
            return;
        }
        let lines = files.iter().flat_map(|file| &file.lines);
        let count = lines.map(|line| line.marks().len().max(1)).sum();
        let summary = query.summary(count, &answer.subject);
        cx.shell.set_status(&summary);
        let in_files = match files.len() {
            0 | 1 => summary,
            count => format!("{summary} in {count} files"),
        };
        *self.summary.borrow_mut() = in_files;
        let is_listed = !files.is_empty();
        self.list.show(files, cx.shell);
        if is_listed {
            self.list.select_line(&answer.origin, answer.row);
            let view = ViewId::literal(VIEW_LOCATIONS);
            cx.shell.show_view(view.clone());
            cx.shell.request_focus(FocusTarget::ViewTree(view));
        }
    }
}

/// The places of each file, in the order in which the files were named first.
fn by_file(places: Vec<Place>) -> Vec<(PathBuf, Vec<Place>)> {
    let mut files: Vec<(PathBuf, Vec<Place>)> = Vec::new();
    let mut known = HashMap::new();
    for place in places {
        let file = *known
            .entry((place.group, place.path.clone()))
            .or_insert_with(|| {
                files.push((place.path.clone(), Vec::new()));
                files.len() - 1
            });
        files[file].1.push(place);
    }
    files
}

/// Reads the lines of `places`, which are in the file that was looked at, from
/// the text that the server had of it.
fn read_file(
    places: Vec<Place>,
    looked: Looked,
    open: &OpenDocuments,
    encoding: Encoding,
) -> FoundFile {
    let seen = open.get(&looked.identity).cloned();
    let text = match &seen {
        Some(seen) => seen.text.clone(),
        None => Rope::from_str(&looked.text.unwrap_or_default()),
    };
    let group = places.first().map_or("", |place| place.group);
    let count = text.len_lines(LineType::LF_CR);
    let mut lines: BTreeMap<usize, (Vec<CodeMark>, Option<String>)> = BTreeMap::new();
    for place in places {
        let row = place.range.start.line as usize;
        let (marks, detail) = lines.entry(row).or_default();
        *detail = detail.take().or(place.detail);
        if row < count {
            let start = text.line_to_byte_idx(row, LineType::LF_CR);
            let end = text::line_content(&text, row).len();
            let byte = |position| {
                text::offset(&text, position, encoding)
                    .map_or(end, |offset| (offset - start).min(end))
            };
            marks.push(CodeMark {
                range: byte(place.range.start)..byte(place.range.end),
                replacement: None,
            });
        }
    }
    let lines = lines.into_iter().map(|(row, (mut marks, detail))| {
        marks.sort_by_key(|mark| mark.range.start);
        let mut end = 0;
        marks.retain(|mark| {
            let is_apart = mark.range.start >= end;
            end = end.max(mark.range.end);
            is_apart
        });
        let line = if row < count {
            text::line_content(&text, row).to_string()
        } else {
            String::new()
        };
        let line = FoundLine::new(row, &line, marks);
        match detail {
            Some(detail) => line.with_detail(detail),
            None => line,
        }
    });
    FoundFile {
        path: looked.identity,
        name: String::new(),
        group: group.to_owned(),
        kind: RowKind::File,
        lines: lines.collect(),
        seen,
        workspace: None,
    }
}

/// The folder in which listed paths start: `root`, or the one above it when a
/// file is in a folder beside it. Any other file is listed with its whole path.
fn listed_from<'a>(root: &'a Path, mut files: impl Iterator<Item = &'a Path>) -> &'a Path {
    let above = root.parent().filter(|above| above.parent().is_some());
    let is_beside =
        |above: &&Path| files.any(|file| file.starts_with(above) && !file.starts_with(root));
    above.filter(is_beside).unwrap_or(root)
}

fn invalid(error: serde_json::Error) -> String {
    format!("the server sent an invalid answer ({error})")
}

pub(crate) fn decode_list<T: serde::de::DeserializeOwned>(value: Value) -> Result<Vec<T>, String> {
    serde_json::from_value::<Option<Vec<T>>>(value)
        .map(Option::unwrap_or_default)
        .map_err(invalid)
}

/// The places in the answer to a search for definitions, declarations or
/// implementations.
pub(crate) fn decode_targets(value: Value) -> Result<Vec<(Uri, Range)>, String> {
    let at = |location: Location| (location.uri, location.range);
    let answer: Option<GotoDefinitionResponse> = serde_json::from_value(value).map_err(invalid)?;
    Ok(match answer {
        None => Vec::new(),
        Some(GotoDefinitionResponse::Scalar(location)) => vec![at(location)],
        Some(GotoDefinitionResponse::Array(locations)) => locations.into_iter().map(at).collect(),
        Some(GotoDefinitionResponse::Link(links)) => (links.into_iter())
            .map(|link| (link.target_uri, link.target_selection_range))
            .collect(),
    })
}

/// Distinguishes an empty reply during server loading from a finished search.
pub(crate) fn decode_reply<T>(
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
pub(crate) const MAX_CALL_ITEMS: usize = 8;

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
        let places: Vec<_> = match self {
            // The lines with the calls in the function that has them.
            Self::Incoming => decode_reply(result, decode_list::<CallHierarchyIncomingCall>)?
                .into_iter()
                .filter_map(|call| Some((path_of(&call.from.uri)?, call)))
                .flat_map(|(path, call)| {
                    (call.from_ranges.into_iter()).map(move |range| Place {
                        group: "Called from",
                        detail: Some(format!("in {}", call.from.name)),
                        ..Place::new(path.clone(), range)
                    })
                })
                .take(limit)
                .collect(),
            Self::Outgoing => decode_reply(result, decode_list::<CallHierarchyOutgoingCall>)?
                .into_iter()
                .filter_map(|call| {
                    Some(Place {
                        group: "Calls to",
                        ..Place::new(path_of(&call.to.uri)?, call.to.selection_range)
                    })
                })
                .take(limit)
                .collect(),
        };
        Ok(places)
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
#[derive(Clone)]
struct Answer {
    /// The search it answers.
    serial: u64,
    query: Query,
    /// The word searched for, or the file name of the document.
    subject: String,
    /// The document asked about, its path and its revision then, and the row of
    /// the place in it.
    document: DocumentId,
    origin: PathBuf,
    revision: u64,
    row: usize,
    generation: Option<u64>,
    /// The folder the server analyses, in which listed paths start.
    root: PathBuf,
    encoding: Encoding,
}

/// The texts that the server had of open documents when it was asked, by path.
/// It read every other file from the disk.
type OpenDocuments = HashMap<PathBuf, SeenText>;

/// What the server tells about a symbol of the workspace.
#[derive(Clone, Debug)]
struct FoundSymbol {
    name: String,
    kind: NameKind,
    /// The module or type that has it, or nothing if the server does not say.
    container: String,
}

/// A place as the server names it, with the path of its file URI.
#[derive(Clone, Debug)]
struct Place {
    path: PathBuf,
    range: Range,
    /// Set in an answer of the symbol search.
    symbol: Option<FoundSymbol>,
    /// The row above the files that belong together.
    group: &'static str,
    /// What to say behind its line.
    detail: Option<String>,
}

impl Place {
    fn new(path: PathBuf, range: Range) -> Self {
        Self {
            path,
            range,
            symbol: None,
            group: "",
            detail: None,
        }
    }

    /// The name of a result of the symbol search.
    fn symbol_name(&self) -> &str {
        self.symbol.as_ref().map_or("", |symbol| &symbol.name)
    }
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

    /// Names the files and puts them in order: the one asked about, then the
    /// others by their path.
    fn arrange(&self, files: &mut [FoundFile]) {
        let base = listed_from(&self.root, files.iter().map(|file| file.path.as_path()));
        let base = base.to_owned();
        for file in files.iter_mut() {
            let name = file.path.strip_prefix(&base).unwrap_or(&file.path);
            file.name = name.display().to_string();
            file.workspace = Some(self.root.clone());
        }
        let groups: Vec<_> = files.iter().map(|file| file.group.clone()).collect();
        files.sort_by_cached_key(|file| {
            let group = groups.iter().position(|group| *group == file.group);
            (group, file.path != self.origin, file.path.clone())
        });
    }

    /// The places in a server's answer, in the server's order, at most
    /// [`MAX_RESULTS`]. Places outside files are left out.
    fn places(&self, value: Value) -> Result<Vec<Place>, String> {
        let places = match self.query {
            Query::Definition
            | Query::Declaration
            | Query::TypeDefinition
            | Query::Implementations => (decode_targets(value)?.into_iter())
                .filter_map(|(uri, range)| Some(Place::new(path_of(&uri)?, range)))
                .take(MAX_RESULTS)
                .collect(),
            Query::References => (decode_list::<Location>(value)?.into_iter())
                .filter_map(|location| Some(Place::new(path_of(&location.uri)?, location.range)))
                .take(MAX_RESULTS)
                .collect(),
            Query::Symbols => symbols::decode(value, &self.origin)
                .map_err(invalid)?
                .into_iter()
                .map(|symbol| Place::new(symbol.path, symbol.selection))
                .collect(),
            Query::WorkspaceSymbols => {
                let symbol = |name: String, kind, container: Option<String>, location: Location| {
                    Some(Place {
                        symbol: Some(FoundSymbol {
                            name,
                            kind: name_kind(kind),
                            container: container.unwrap_or_default(),
                        }),
                        ..Place::new(path_of(&location.uri)?, location.range)
                    })
                };
                let answer: Option<WorkspaceSymbolResponse> =
                    serde_json::from_value(value).map_err(invalid)?;
                match answer {
                    None => Vec::new(),
                    Some(WorkspaceSymbolResponse::Flat(symbols)) => (symbols.into_iter())
                        .filter_map(|found| {
                            symbol(found.name, found.kind, found.container_name, found.location)
                        })
                        .take(MAX_RESULTS)
                        .collect(),
                    Some(WorkspaceSymbolResponse::Nested(symbols)) => (symbols.into_iter())
                        .filter_map(|found| {
                            let OneOf::Left(location) = found.location else {
                                return None;
                            };
                            symbol(found.name, found.kind, found.container_name, location)
                        })
                        .take(MAX_RESULTS)
                        .collect(),
                }
            }
            Query::CallHierarchy => unreachable!("call hierarchy uses multiple replies"),
        };
        Ok(places)
    }

    /// The texts that the server has of open documents, or that are the ones of
    /// their files.
    fn open_documents(&self, servers: &LanguageServers, shell: &Shell) -> OpenDocuments {
        let mut open = SeenText::of_open_documents(shell);
        open.retain(|_, seen| {
            let session = (shell.document(seen.document))
                .and_then(|document| document.provider.analysis_session());
            servers.has_text(self.document, seen.document, seen.revision)
                || session.is_some_and(|session| !session.status().dirty)
        });
        open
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

/// Explains why no server will ever answer this request about the active document.
/// One that only starts or that failed is no reason.
pub(crate) fn served(servers: &LanguageServers, shell: &Shell, method: &str) -> Result<(), String> {
    let (document, _) = active_session(shell).map_err(|error| error.to_string())?;
    match servers.check(document, method) {
        Err(error @ (RequestError::NotServed | RequestError::Unsupported { .. })) => {
            Err(error.to_string())
        }
        _ => Ok(()),
    }
}

/// Lists what was found last; selecting a row shows its place.
pub(crate) struct LocationsView(pub(crate) Rc<Navigation>);

impl ViewProvider for LocationsView {
    fn content(&self, _: &Shell) -> ViewContent {
        let summary = self.0.summary.borrow().clone();
        let roots = self.0.list.rows();
        let empty_hint = if summary.is_empty() {
            "Find References lists the uses of the name at the caret here".to_owned()
        } else {
            summary.clone()
        };
        ViewContent::Tree(TreeModel {
            bar: (!roots.is_empty()).then(|| BarModel {
                summary: Some(summary),
                ..BarModel::default()
            }),
            roots,
            selected: self.0.list.selected(),
            follows: Some(Followed::Nothing),
            empty_hint,
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.0.list.handle(&event, cx.shell);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use std::{
        fs,
        sync::Arc,
        time::{Duration, Instant},
    };

    use retrowork_editor::{COMMAND_BACK, COMMAND_SAVE, COMMAND_SAVE_AS, DOCUMENT_SOURCE};
    use retrowork_platform::{
        CommandId, DocumentKind, Platform, ViewTarget, document_session::SourceEvent,
    };
    use serde_json::json;

    use super::*;
    use crate::{
        files::{Look, tests::Controlled},
        servers::open_session,
    };

    /// The module with a controlled way of looking at the files of results.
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

    const PATIENCE: Duration = Duration::from_secs(20);

    /// Opens `file` and waits for its text.
    fn open(platform: &mut Platform, file: &Path) -> DocumentId {
        let resource = file.display().to_string();
        let kind = DocumentKind::literal(DOCUMENT_SOURCE);
        platform.shell_mut().open_document(kind, resource);
        platform.flush_requests().unwrap();
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some((document, _)) = open_session(platform.shell(), file) {
                return document;
            }
            assert!(Instant::now() < deadline, "{file:?} did not load");
            platform.wait(Duration::from_millis(20));
            platform.pump();
        }
    }

    /// `main.rs` open in a platform whose searches wait until the test lets the
    /// worker look at each file.
    struct Asked {
        _directory: tempfile::TempDir,
        folder: PathBuf,
        platform: Platform,
        files: Controlled,
        main: DocumentId,
    }

    impl Asked {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let folder = fs::canonicalize(directory.path()).unwrap();
            fs::write(folder.join("main.rs"), "fn main() { greet(); }\n").unwrap();
            let (files, look) = Controlled::new();
            let mut platform = Platform::builder()
                .module(retrowork_editor::EditorModule)
                .module(ControlledFiles(look))
                .build();
            assert!(platform.modules().iter().all(|module| module.is_active()));
            let main = open(&mut platform, &folder.join("main.rs"));
            let mut asked = Self {
                _directory: directory,
                platform,
                files,
                main,
                folder,
            };
            asked.caret(main, TextPoint::default());
            asked
        }

        fn file(&self, name: &str) -> PathBuf {
            self.folder.join(name)
        }

        /// The front end reports each caret that it is asked to show.
        fn caret(&mut self, document: DocumentId, point: TextPoint) {
            self.platform.shell_mut().set_cursor(document, point);
            self.platform.pump();
        }

        fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
            let deadline = Instant::now() + PATIENCE;
            while !done(self) {
                assert!(Instant::now() < deadline, "timed out waiting until {what}");
                self.platform.wait(Duration::from_millis(20));
                self.platform.pump();
            }
        }

        fn edit(&mut self, name: &str, text: &str) {
            let (document, _) = open_session(self.platform.shell(), &self.file(name)).unwrap();
            self.event(
                ViewTarget::Document(document),
                SourceEvent::Edited(text.into()).into(),
            );
        }

        fn event(&mut self, target: ViewTarget, event: ViewEvent) {
            self.platform.view_event(&target, event).unwrap();
            self.platform.pump();
        }

        fn select(&mut self, row: &str) {
            let view = ViewTarget::View(ViewId::literal(VIEW_LOCATIONS));
            self.event(view, ViewEvent::TreeSelect(row.into()));
        }

        /// Hands the answer `value` to a search for `query` in `main.rs`, as the
        /// reply of a server does. The search looks at `looks` files.
        fn answer(&mut self, query: Query, value: Value, looks: usize) {
            let before = self.files.looks().len();
            let main = self.main;
            let navigation = self.platform.services().get::<Navigation>().unwrap();
            let session = self.platform.shell().document(main).unwrap();
            let session = session.provider.session().unwrap();
            let answer = Answer {
                serial: navigation.begin_search(),
                query,
                subject: "greet".into(),
                document: main,
                origin: session.path(),
                revision: session.revision(),
                row: 0,
                generation: None,
                root: self.folder.clone(),
                encoding: Encoding::Utf16,
            };
            let reply = move |cx: &mut CommandContext<'_>| {
                let navigation = cx.services.get::<Navigation>().unwrap();
                let open = answer.open_documents(&navigation.servers, cx.shell);
                let loading = None;
                let answered = crate::servers::Answered { value, loading };
                navigation.answer(answer, open, Ok(answered), cx);
            };
            let inbox = self.platform.services().inbox();
            inbox.try_post(Box::new(reply)).unwrap();
            self.platform.pump();
            for look in 1..=looks {
                self.files.wait_for_looks(before + look);
                self.files.release();
            }
        }

        fn tree(&self) -> TreeModel {
            match self.platform.view_content(&ViewId::literal(VIEW_LOCATIONS)) {
                Some(ViewContent::Tree(tree)) => tree,
                other => panic!("not a tree: {other:?}"),
            }
        }

        /// The rows as a user reads them, without the files.
        fn rows(&self) -> Vec<String> {
            let rows = self.tree().into_visible();
            (rows.iter().filter(|(_, row)| !row.is_folder))
                .map(|(_, row)| row.display_label())
                .collect()
        }

        /// The active file and where it was last asked to show its caret.
        fn shown(&self) -> (String, Option<TextPoint>) {
            let document = self.platform.shell().active_document().unwrap();
            let name = file_name(Path::new(&document.resource));
            match document.provider.content(self.platform.shell()) {
                ViewContent::Source(source) => (name, source.reveal.map(|reveal| reveal.point)),
                other => panic!("not a source: {other:?}"),
            }
        }

        fn until_shown(&mut self, name: &str, line: usize, column: usize) {
            let place = (name.to_owned(), Some(TextPoint::new(line, column)));
            self.until(&format!("{place:?} is shown"), |asked| {
                asked.shown() == place && {
                    let document = asked.platform.shell().active_document().unwrap();
                    document.provider.loaded() == Some(Ok(()))
                }
            });
            let id = self.platform.shell().active_document().unwrap().id;
            self.caret(id, TextPoint::new(line, column));
        }
    }

    fn location(file: &Path, line: u32, character: u32) -> Value {
        json!({
            "uri": format!("file://{}", file.display()),
            "range": {
                "start": { "line": line, "character": character },
                "end": { "line": line, "character": character + 5 },
            },
        })
    }

    #[test]
    fn a_slow_look_at_a_linked_file_keeps_the_ui_responsive_and_ends_at_its_place() {
        let mut asked = Asked::new();
        let (lib, link) = (asked.file("lib.rs"), asked.file("link.rs"));
        let line = "pub const ROCKET: &str = \"🚀\"; pub fn greet() {}";
        fs::write(&lib, format!("{line}\n")).unwrap();
        std::os::unix::fs::symlink(&lib, &link).unwrap();
        let before = &line[..line.find("greet").unwrap()];
        let units = before.encode_utf16().count() as u32;

        asked.answer(Query::Definition, location(&link, 0, units), 0);
        asked.files.wait_for_looks(1);
        // The UI goes on while the worker looks at the link.
        asked.platform.shell().output().append("Row", Tone::Normal);
        let clear = CommandId::literal(retrowork_platform::core::COMMAND_CLEAR_OUTPUT);
        asked.platform.execute(&clear, None).unwrap();
        assert_eq!(asked.platform.shell().status(), "Output cleared");
        assert_eq!(
            asked.platform.shell().documents().len(),
            1,
            "nothing opened"
        );

        asked.files.release();
        asked.until_shown("lib.rs", 1, before.chars().count() + 1);
        assert_eq!(asked.files.looks(), [link]);
        let back = CommandId::literal(COMMAND_BACK);
        asked.platform.execute(&back, None).unwrap();
        assert_eq!(asked.shown().0, "main.rs");
        assert!(
            asked
                .platform
                .command_disabled_reason(&back, None)
                .is_some()
        );
    }

    #[test]
    fn references_lead_to_their_lines_after_edits_and_back_leads_to_the_search() {
        let mut asked = Asked::new();
        let (lib, main) = (asked.file("lib.rs"), asked.file("main.rs"));
        fs::write(&lib, "pub fn greet() {}\n\nfn a() { greet(); greet() }\n").unwrap();
        let references = json!([
            location(&lib, 2, 18),
            location(&lib, 2, 9),
            location(&lib, 0, 7),
            location(&main, 0, 12),
        ]);
        asked.answer(Query::References, references, 2);
        asked.until("the references are listed", |asked| {
            !asked.rows().is_empty()
        });
        assert_eq!(
            asked.rows(),
            [
                "1: fn main() { greet(); }",
                "1: pub fn greet() {}",
                "3: fn a() { greet(); greet() }"
            ]
        );
        let tree = asked.tree();
        assert_eq!(
            tree.bar.unwrap().summary.unwrap(),
            "4 references to `greet` in 2 files"
        );
        assert_eq!(
            tree.selected.as_deref(),
            Some("main.rs:1"),
            "where it began"
        );
        let marks = &tree.roots[1].children[1].code.as_ref().unwrap().marks;
        let marks: Vec<_> = marks.iter().map(|mark| mark.range.clone()).collect();
        assert_eq!(marks, [9..14, 18..23]);

        asked.select("lib.rs:3");
        asked.until_shown("lib.rs", 3, 10);
        asked.edit(
            "lib.rs",
            "pub fn greet() {}\n\n// Runs.\nfn a() { hello(); greet() }\n",
        );
        let renamed = "pub fn hello() {}\n\n// Runs.\nfn a() { hello(); greet() }\n";
        asked.edit("lib.rs", renamed);
        assert_eq!(
            asked.rows()[1..],
            [
                "1: pub fn hello() {} [changed]",
                "4: fn a() { hello(); greet() }"
            ]
        );
        asked.select("lib.rs:1");
        asked.until_shown("lib.rs", 1, 1);
        asked.select("lib.rs:3");
        asked.until_shown("lib.rs", 4, 19);
        assert_eq!(asked.platform.shell().documents().len(), 2);

        // However many results were looked at, one step leads back.
        let back = CommandId::literal(COMMAND_BACK);
        asked.platform.execute(&back, None).unwrap();
        assert_eq!(asked.shown().0, "main.rs");
    }

    #[test]
    fn a_definition_is_found_after_its_file_changed_since_the_server_read_it() {
        let mut asked = Asked::new();
        let lib = asked.file("lib.rs");
        fs::write(&lib, "pub fn greet() {}\n").unwrap();
        // The open target gets a line while the worker resolves its path.
        open(&mut asked.platform, &lib);
        asked.platform.activate_document(asked.main);
        asked.answer(Query::Definition, location(&lib, 0, 7), 0);
        asked.files.wait_for_looks(1);
        asked.edit("lib.rs", "// Moved down.\npub fn greet() {}\n");
        let save = CommandId::literal(COMMAND_SAVE);
        let (document, session) = open_session(asked.platform.shell(), &lib).unwrap();
        asked.platform.activate_document(document);
        asked.platform.execute(&save, None).unwrap();
        asked.until("the target is saved", |_| {
            let status = session.status();
            !status.dirty && !status.saving
        });
        asked.platform.activate_document(asked.main);
        asked.files.release();
        asked.until_shown("lib.rs", 2, 8);

        // The closed target changed after the worker read it.
        let other = asked.file("other.rs");
        fs::write(&other, "pub fn greet() {}\n").unwrap();
        let references = json!([location(&other, 0, 7), location(&lib, 1, 7)]);
        asked.answer(Query::References, references, 2);
        asked.until("the references are listed", |asked| asked.rows().len() == 2);
        fs::write(&other, "// One.\n// Two.\npub fn greet() {}\n").unwrap();
        asked.select("other.rs:1");
        asked.until_shown("other.rs", 3, 8);
    }

    #[test]
    fn a_new_search_stops_looking_at_the_files_of_the_previous_one() {
        let mut asked = Asked::new();
        let (first, second) = (asked.file("a.rs"), asked.file("b.rs"));
        fs::write(&first, "fn a() { greet(); }\n").unwrap();
        fs::write(&second, "fn b() { greet(); }\n").unwrap();
        let references = json!([location(&first, 0, 9), location(&second, 0, 9)]);
        asked.answer(Query::References, references, 0);
        asked.files.wait_for_looks(1);

        // Document symbols of the open file name only that file.
        let symbols = json!([{
            "name": "main",
            "kind": 12,
            "range": location(&first, 0, 0)["range"],
            "selectionRange": location(&first, 0, 3)["range"],
        }]);
        asked.answer(Query::Symbols, symbols, 0);
        asked.files.release();
        asked.files.wait_for_looks(2);
        asked.files.release();
        asked.until("the symbols are listed", |asked| asked.rows().len() == 1);
        let looks = [first, asked.file("main.rs")];
        assert_eq!(asked.files.looks(), looks, "the second was never read");
        assert_eq!(asked.rows(), ["1: fn main() { greet(); }"]);
        let summary = asked.tree().bar.unwrap().summary;
        assert_eq!(summary.unwrap(), "1 symbol in `greet`");
    }

    #[test]
    fn results_read_while_the_origin_changed_are_not_shown() {
        let refused = "the document changed before the language server answered";
        let edited = |asked: &mut Asked| asked.edit("main.rs", "fn main() {}\n");
        let renamed = |asked: &mut Asked| {
            let renamed = asked.file("renamed.rs");
            let save_as = CommandId::literal(COMMAND_SAVE_AS);
            let path = json!({ "path": renamed });
            asked.platform.execute(&save_as, Some(&path)).unwrap();
            asked.until("the origin is renamed", |asked| {
                open_session(asked.platform.shell(), &renamed).is_some()
            });
        };
        let closed = |asked: &mut Asked| {
            asked.platform.close_document(asked.main);
        };
        let changes: [&dyn Fn(&mut Asked); 3] = [&edited, &renamed, &closed];
        for change in changes {
            let mut asked = Asked::new();
            let lib = asked.file("lib.rs");
            fs::write(&lib, "pub fn greet() {}\n").unwrap();
            asked.answer(Query::Definition, location(&lib, 0, 7), 0);
            asked.files.wait_for_looks(1);
            change(&mut asked);
            asked.files.release();
            asked.until("the answer is refused", |asked| {
                asked.platform.shell().status().ends_with(refused)
            });
            let documents = asked.platform.shell().documents();
            assert!(documents.iter().all(|document| document.id == asked.main));
        }
    }

    #[test]
    fn summaries_name_the_subject_and_the_count() {
        for (query, count, subject, summary) in [
            (Query::References, 0, "x", "No references to `x` found"),
            (Query::Definition, 1, "x", "1 definition of `x`"),
            (Query::Symbols, 3, "main.rs", "3 symbols in `main.rs`"),
            (Query::References, 2, "", "2 references"),
            (
                Query::Definition,
                0,
                "",
                "No definitions found at the caret",
            ),
            (
                Query::References,
                MAX_RESULTS,
                "new",
                "The first 1000 references to `new`",
            ),
        ] {
            assert_eq!(query.summary(count, subject), summary);
        }
    }

    #[test]
    fn names_start_at_the_project_unless_a_file_is_beside_it() {
        let root = Path::new("/home/work/app");
        let from = |files: &[&str]| listed_from(root, files.iter().map(Path::new)).to_owned();
        assert_eq!(
            from(&["/home/work/app/src/main.rs", "/usr/lib/std.rs"]),
            root
        );
        let beside = [
            "/home/work/app/src/main.rs",
            "/home/work/greeter/src/lib.rs",
        ];
        assert_eq!(from(&beside), Path::new("/home/work"));
    }
}
