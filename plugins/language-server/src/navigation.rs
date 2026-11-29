//! Go to Definition, Find References and Document Symbols for the cursor of
//! the active source document, and the Navigation view that lists results.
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
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use lsp_types::{
    DocumentSymbol, DocumentSymbolParams, DocumentSymbolResponse, GotoDefinitionParams,
    GotoDefinitionResponse, Location, Position, ReferenceContext, ReferenceParams,
    TextDocumentIdentifier, TextDocumentPositionParams, Uri,
    request::{DocumentSymbolRequest, GotoDefinition, References, Request as _},
};
use retrowork_platform::{
    CommandContext, CommandError, DocumentId, DocumentObserver, Inbox, Shell, TableColumn,
    TableModel, TableRow, TextPoint, Tone, ViewContent, ViewEvent, ViewId, ViewProvider,
    document_session::DocumentSession,
};
use serde_json::Value;

use crate::{
    LanguageServers, RequestError, RequestHandle, VIEW_LOCATIONS,
    files::{FileWorker, Looks},
    found::{self, Found, Loaded, Seen, file_name},
    servers::path_of,
    text::{self, Encoding},
};

/// Results listed at most; a server that answers with more has the rest
/// ignored.
pub const MAX_RESULTS: usize = 1000;

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Query {
    Definition,
    References,
    Symbols,
}

impl Query {
    fn method(self) -> &'static str {
        match self {
            Self::Definition => GotoDefinition::METHOD,
            Self::References => References::METHOD,
            Self::Symbols => DocumentSymbolRequest::METHOD,
        }
    }

    fn params(self, document: TextDocumentIdentifier, position: Position) -> Value {
        let at = TextDocumentPositionParams {
            text_document: document.clone(),
            position,
        };
        let value = match self {
            Self::Definition => serde_json::to_value(GotoDefinitionParams {
                text_document_position_params: at,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            }),
            Self::References => serde_json::to_value(ReferenceParams {
                text_document_position: at,
                context: ReferenceContext {
                    include_declaration: true,
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            }),
            Self::Symbols => serde_json::to_value(DocumentSymbolParams {
                text_document: document,
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            }),
        };
        value.expect("protocol parameters serialize")
    }

    /// The command's title, for menus and messages.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Definition => "Go to Definition",
            Self::References => "Find References",
            Self::Symbols => "Document Symbols",
        }
    }

    /// Describes `count` results about `subject`, a word or a file name.
    fn summary(self, count: usize, subject: &str) -> String {
        let (one, many, relation) = match self {
            Self::Definition => ("definition", "definitions", "of"),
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
}

/// The searches of the application and their latest results.
pub(crate) struct Navigation {
    servers: Rc<LanguageServers>,
    inbox: Inbox,
    pending: RefCell<Option<RequestHandle>>,
    /// Numbers searches, so the answer of a superseded one is not shown.
    serial: Cell<u64>,
    results: RefCell<Results>,
    /// Looks at the files of the latest answer.
    files: FileWorker,
    /// A result in a closed file that was opened and waits for its text,
    /// with the search that found it.
    opening: RefCell<Option<(Found, Query)>>,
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
            files,
            opening: RefCell::default(),
        }
    }

    /// Opens the place of a current result. A file that was closed when the
    /// answer arrived and has not loaded since is opened first; its cursor
    /// moves once its text has loaded and is found to be the text the server
    /// read. When it has loaded already, the jump names its place at once, so
    /// that a place left in the same file is remembered.
    fn open(&self, found: &Found, query: Query, shell: &mut Shell) {
        self.opening.take();
        let loaded = Loaded::find(shell, &found.file);
        match (&found.seen, found.point(shell), loaded) {
            (Seen::Open(..), Some(point), _) => {
                retrowork_editor::open_source(shell, &found.file, point);
            }
            (Seen::Closed(_), _, Some(loaded)) if found.matches(&loaded.text) => {
                let point = found.point_in(&loaded.text);
                retrowork_editor::open_source(shell, &found.file, point);
            }
            (Seen::Closed(_), _, Some(_)) => shell.set_status(outdated(found, query)),
            _ => {
                *self.opening.borrow_mut() = Some((found.clone(), query));
                retrowork_editor::open_source_file(shell, &found.file);
            }
        }
    }

    /// Why searches cannot run now, for command availability.
    pub(crate) fn available(&self, shell: &Shell) -> Result<(), String> {
        available(&self.servers, shell)
    }

    /// Numbers a new search and stops looking at the files of the previous
    /// one, whose answer will not be shown.
    fn begin_search(&self) -> u64 {
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        self.files.cancel();
        serial
    }

    /// Asks the server of the active document about its cursor. The answer
    /// arrives later; a search still waiting is withdrawn.
    pub(crate) fn search(
        self: &Rc<Self>,
        query: Query,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (document, session) = active_session(cx.shell)?;
        let encoding = self.servers.encoding(document);
        let (text, cursor, origin) = (session.text(), session.cursor(), session.path());
        let revision = session.revision();
        let position = text::position(&text, cursor, encoding);
        let subject = match query {
            Query::Symbols => file_name(&origin),
            _ => text::word_at(&text, cursor),
        };
        if let Some(previous) = self.pending.take() {
            self.servers.cancel(&previous);
        }
        let serial = self.begin_search();
        let root = (self.servers.root(document))
            .or_else(|| origin.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        let this = Rc::clone(self);
        let reply_subject = subject.clone();
        let handle = self
            .servers
            .request_with_loading(
                cx.shell,
                document,
                query.method(),
                |identifier| query.params(identifier, position),
                move |result, cx| {
                    this.pending.take();
                    let answer = Answer {
                        serial,
                        query,
                        subject: reply_subject,
                        document,
                        origin,
                        revision,
                        root,
                        encoding,
                    };
                    this.answer(answer, result, cx);
                },
            )
            .map_err(|error| CommandError::failed(format!("{}: {error}", query.title())))?;
        *self.pending.borrow_mut() = Some(handle);
        cx.shell
            .set_status(format!("{}: asking about `{subject}`…", query.title()));
        Ok(())
    }

    /// Reads an answer, then has the worker look at the files it names; the
    /// results are shown when it is done.
    fn answer(
        &self,
        answer: Answer,
        result: Result<crate::servers::Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        let title = answer.query.title();
        let places = result
            .map_err(|error| error.to_string())
            .and_then(|result| {
                let places = answer.places(result.value)?;
                if let Some(name) = result.loading
                    && places.is_empty()
                {
                    return Err(RequestError::Loading(name).to_string());
                }
                Ok(places)
            });
        let places = match places {
            Ok(places) => places,
            Err(error) => {
                let message = format!("{title}: {error}");
                cx.shell.output().append(&message, Tone::Warning);
                cx.shell.set_status(message);
                return;
            }
        };
        let mut paths: Vec<PathBuf> = places.iter().map(|place| place.path.clone()).collect();
        paths.sort();
        paths.dedup();
        // What the open documents are now, when the answer describes them;
        // one that changes while the worker runs makes its results outdated.
        let open = answer.open_documents(&self.servers, cx.shell);
        let inbox = cx.services.inbox();
        let submitted = self.files.submit(paths, move |looks| {
            let _ = inbox.post_blocking(Box::new(move |cx| {
                if let Some(navigation) = cx.services.get::<Navigation>() {
                    navigation.show(answer, places, &looks, &open, cx);
                }
            }));
        });
        if let Err(error) = submitted {
            cx.shell.set_status(format!(
                "{title}: cannot read the files of the results: {error}"
            ));
        }
    }

    /// Shows the results of the latest search: one current definition opens
    /// at once; other results, also none, replace the Navigation view's.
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
        if !answer.asked_about_current_text(cx.shell) {
            let message = format!("{}: {}", query.title(), RequestError::Outdated);
            cx.shell.output().append(&message, Tone::Warning);
            cx.shell.set_status(message);
            return;
        }
        let found = answer.found(places, looks, open);
        if query == Query::Definition && found.len() == 1 && found[0].is_current(cx.shell) {
            self.open(&found[0], query, cx.shell);
            return;
        }
        let summary = query.summary(found.len(), &answer.subject);
        cx.shell.set_status(&summary);
        let listed = !found.is_empty();
        *self.results.borrow_mut() = Results {
            query: Some(query),
            summary,
            base: found::common_folder(&answer.root, &found),
            found,
            selected: None,
        };
        if listed {
            cx.shell.show_view(ViewId::literal(VIEW_LOCATIONS));
        }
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
    /// The folder the server analyses, where listed paths start at most.
    root: PathBuf,
    encoding: Encoding,
}

/// What the open documents were when an answer arrived, by their paths.
type OpenDocuments = HashMap<PathBuf, Seen>;

/// A place as the server names it, with the path of its file URI.
struct Place {
    name: String,
    kind: String,
    path: PathBuf,
    start: Position,
}

impl Answer {
    /// Whether the document asked about still has the text and path it had.
    fn asked_about_current_text(&self, shell: &Shell) -> bool {
        (shell.document(self.document))
            .and_then(|document| document.provider.session())
            .is_some_and(|session| {
                session.revision() == self.revision && session.path() == self.origin
            })
    }

    /// The places in a server's answer, in the server's order, at most
    /// [`MAX_RESULTS`]. Places outside files are left out.
    fn places(&self, value: Value) -> Result<Vec<Place>, String> {
        let invalid =
            |error: serde_json::Error| format!("the server sent an invalid answer ({error})");
        let at = |name: &str, kind: &str, uri: &Uri, start: Position| {
            Some(Place {
                name: name.to_owned(),
                kind: kind.to_owned(),
                path: path_of(uri)?,
                start,
            })
        };
        let subject = self.subject.as_str();
        let mut places: Vec<Place> = match self.query {
            Query::Definition => {
                match serde_json::from_value::<Option<GotoDefinitionResponse>>(value)
                    .map_err(invalid)?
                {
                    None => Vec::new(),
                    Some(GotoDefinitionResponse::Scalar(location)) => {
                        (at(subject, "definition", &location.uri, location.range.start))
                            .into_iter()
                            .collect()
                    }
                    Some(GotoDefinitionResponse::Array(locations)) => (locations.iter())
                        .filter_map(|location| {
                            at(subject, "definition", &location.uri, location.range.start)
                        })
                        .collect(),
                    Some(GotoDefinitionResponse::Link(links)) => (links.iter())
                        .filter_map(|link| {
                            let start = link.target_selection_range.start;
                            at(subject, "definition", &link.target_uri, start)
                        })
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
                .collect(),
            Query::Symbols => {
                match serde_json::from_value::<Option<DocumentSymbolResponse>>(value)
                    .map_err(invalid)?
                {
                    None => Vec::new(),
                    Some(DocumentSymbolResponse::Flat(symbols)) => (symbols.iter())
                        .filter_map(|symbol| {
                            let kind = format!("{:?}", symbol.kind);
                            let location = &symbol.location;
                            at(&symbol.name, &kind, &location.uri, location.range.start)
                        })
                        .collect(),
                    Some(DocumentSymbolResponse::Nested(symbols)) => {
                        let mut places = Vec::new();
                        flatten(symbols, 0, &self.origin, &mut places);
                        places
                    }
                }
            }
        };
        places.truncate(MAX_RESULTS);
        Ok(places)
    }

    /// What every open document with an editing session is, by its path:
    /// its revision, if the answering server had that text or the document
    /// has no unsaved edits, and otherwise unknown to the server.
    fn open_documents(&self, servers: &LanguageServers, shell: &Shell) -> OpenDocuments {
        (shell.documents().iter())
            .filter_map(|document| {
                let session = document.provider.session()?;
                let revision = session.revision();
                let seen = if servers.has_text(self.document, document.id, revision)
                    || !session.status().dirty
                {
                    Seen::Open(document.id, revision)
                } else {
                    Seen::Unknown
                };
                Some((session.path(), seen))
            })
            .collect()
    }

    /// The results at `places`, each with its file's document identity as
    /// the worker resolved it, and what that file was when the answer
    /// arrived: one of the `open` documents, or closed with the digest the
    /// worker read.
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

/// Lists nested symbols depth first, each name indented by its depth.
fn flatten(symbols: Vec<DocumentSymbol>, depth: usize, path: &Path, places: &mut Vec<Place>) {
    for symbol in symbols {
        if places.len() >= MAX_RESULTS {
            return;
        }
        places.push(Place {
            name: format!("{}{}", "  ".repeat(depth), symbol.name),
            kind: format!("{:?}", symbol.kind),
            path: path.to_path_buf(),
            start: symbol.selection_range.start,
        });
        flatten(symbol.children.unwrap_or_default(), depth + 1, path, places);
    }
}

/// The active document and its editing session.
pub(crate) fn active_session(shell: &Shell) -> Result<(DocumentId, DocumentSession), CommandError> {
    shell
        .active_document()
        .and_then(|document| Some((document.id, document.provider.session()?)))
        .ok_or_else(|| CommandError::failed("Open a source file first"))
}

/// Why the active document cannot be asked anything now: it has no editing
/// session or no server that is ready for it.
pub(crate) fn available(servers: &LanguageServers, shell: &Shell) -> Result<(), String> {
    let (document, _) = active_session(shell).map_err(|error| error.to_string())?;
    servers.check(document).map_err(|error| error.to_string())
}

impl DocumentObserver for Navigation {
    /// Places the cursor of a file opened for a result once its text has
    /// loaded, or says why it does not.
    fn documents_changed(&self, shell: &Shell) {
        let loaded = (self.opening.borrow().as_ref())
            .and_then(|(found, _)| Loaded::find(shell, &found.file));
        let Some(loaded) = loaded else {
            return;
        };
        let (found, query) = self.opening.take().expect("checked above");
        let point = found
            .matches(&loaded.text)
            .then(|| found.point_in(&loaded.text));
        let (file, refusal) = (found.file.clone(), outdated(&found, query));
        // The observer cannot change the shell, so the next turn moves the
        // cursor, after checking that the document did not change meanwhile.
        let posted = self.inbox.try_post(Box::new(move |cx| {
            reveal(cx.shell, &loaded, &file, point, &refusal)
        }));
        // A full inbox leaves the result waiting for a later turn.
        if posted.is_err() {
            *self.opening.borrow_mut() = Some((found, query));
        }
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
) {
    match point {
        Some(point) if loaded.is_current(shell, file) => {
            retrowork_editor::reveal_source(shell, file, point)
        }
        _ => shell.set_status(refusal),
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

/// Lists the latest results; selecting one opens its place.
pub(crate) struct LocationsView(pub(crate) Rc<Navigation>);

impl ViewProvider for LocationsView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let results = self.0.results.borrow();
        let rows: Vec<TableRow> = (results.found.iter())
            .map(|found| {
                let mut location = found.location(shell, &results.base);
                let tone = if found.is_current(shell) {
                    Tone::Normal
                } else {
                    location.push_str(" (outdated)");
                    Tone::Muted
                };
                TableRow {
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
            filter: None,
            summary: if results.query.is_none() {
                "Use Go to Definition, Find References or Document Symbols on a source file.".into()
            } else {
                results.summary.clone()
            },
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let ViewEvent::RowSelect(row) = event else {
            return Ok(());
        };
        let mut results = self.0.results.borrow_mut();
        let Some(found) = results.found.get(row).cloned() else {
            return Ok(());
        };
        results.selected = Some(row);
        let query = results.query.unwrap_or(Query::References);
        drop(results);
        if !found.is_current(cx.shell) {
            return Err(CommandError::failed(outdated(&found, query)));
        }
        self.0.open(&found, query, cx.shell);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Instant};

    use retrowork_editor::{COMMAND_SAVE_AS, DOCUMENT_SOURCE, EditorModule};
    use retrowork_platform::{
        CommandId, DocumentKind, Platform, ViewTarget, core::COMMAND_CLEAR_OUTPUT,
        document_session::SourceEvent,
    };
    use std::sync::Arc;

    use retrowork_platform::document_file;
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
        platform
            .execute(&CommandId::literal(COMMAND_CLEAR_OUTPUT), None)
            .unwrap();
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
        platform
            .execute(&CommandId::literal(COMMAND_CLEAR_OUTPUT), None)
            .unwrap();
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
        platform
            .execute(&CommandId::literal(COMMAND_CLEAR_OUTPUT), None)
            .unwrap();
        settle(&mut platform, "the origin loads", |platform| {
            open_session(platform.shell(), &main).is_some()
        });
        let id = platform.shell().active_document().unwrap().id;
        (directory, platform, id, main, lib)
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
        platform
            .execute(&CommandId::literal(COMMAND_CLEAR_OUTPUT), None)
            .unwrap();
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
            encoding: Encoding::Utf16,
        };
        platform
            .services()
            .inbox()
            .try_post(Box::new(move |cx| {
                let navigation = cx.services.get::<Navigation>().unwrap();
                navigation.answer(
                    answer,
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
            .execute(&CommandId::literal(COMMAND_CLEAR_OUTPUT), None)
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
        platform
            .execute(&CommandId::literal(COMMAND_CLEAR_OUTPUT), None)
            .unwrap();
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
        settle(&mut platform, "the definition is listed", |platform| {
            rows(platform) == 1
        });
        assert_eq!(reveal(&platform), shown, "the cursor did not move");
        assert_eq!(platform.shell().active_document().unwrap().id, id);
        match platform.view_content(&ViewId::literal(VIEW_LOCATIONS)) {
            Some(ViewContent::Table(table)) => {
                assert_eq!(table.rows[0].cells[2], "lib.rs:1 (outdated)");
            }
            other => panic!("not a table: {other:?}"),
        }
        let selected = platform.view_event(
            &ViewTarget::View(ViewId::literal(VIEW_LOCATIONS)),
            ViewEvent::RowSelect(0),
        );
        assert_eq!(
            selected.unwrap_err().to_string(),
            "This result does not reflect the current text of lib.rs; run Go to Definition again"
        );
        assert_eq!(reveal(&platform), shown);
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
