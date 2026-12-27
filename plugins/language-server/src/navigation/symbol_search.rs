//! The list of Go to Symbol, which typing a part of a name narrows.
//!
//! The server of the active project answers, also when none of its files is open. It
//! is started for that, and gets what was typed as soon as it is ready. While it reads
//! the project it knows only a part of the symbols, so it is asked again afterwards.

use std::{cmp::Reverse, collections::HashSet, iter, mem, path::Path, rc::Rc};

use lsp_types::{
    Location, OneOf, SymbolKind, WorkspaceSymbolParams, WorkspaceSymbolResponse,
    request::{Request as _, WorkspaceSymbolRequest},
};
use nucleo::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use retrowork_editor::{MENU_GO, found::FoundFile};
use retrowork_platform::{
    ActivationContext, ActivationError, ChooserModel, ChooserRow, CommandContext,
    CommandDefinition, CommandError, CommandId, Document, DocumentObserver, MenuId, NameKind,
    RowKind, Shell, ViewContent, ViewEvent, ViewId, ViewLocation, ViewProvider, core::MENU_START,
    counted,
};
use serde_json::Value;

use super::{
    MAX_RESULTS, Navigation, OpenDocuments, Place, by_file, invalid, listed_from, read_file,
};
use crate::{
    COMMAND_WORKSPACE_SYMBOLS, RequestError, VIEW_SYMBOLS,
    outline::name_kind,
    servers::{Answered, ServerKey, Serving, path_of},
};

const TITLE: &str = "Go to Symbol";
const METHOD: &str = WorkspaceSymbolRequest::METHOD;

/// Contributes the list with its command.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    navigation: &Rc<Navigation>,
) -> Result<(), ActivationError> {
    let view = Rc::new(SymbolsView(Rc::clone(navigation)));
    cx.observe_documents(view.clone());
    cx.view(
        ViewId::literal(VIEW_SYMBOLS),
        TITLE,
        ViewLocation::Dialog,
        0,
        view,
    )?;
    let (opener, checker) = (Rc::clone(navigation), Rc::clone(navigation));
    let command = CommandId::literal(COMMAND_WORKSPACE_SYMBOLS);
    cx.register_command(
        CommandDefinition::new(command.clone(), TITLE, move |cx| opener.choose_symbol(cx))
            .available_when(move |shell, _, _| checker.symbol_server(shell).map(drop)),
    )?;
    for (menu, order) in [(MENU_GO, 101), (MENU_START, 1)] {
        let menu = MenuId::literal(menu);
        cx.menu_item(
            menu,
            "workspace-symbols",
            TITLE,
            command.clone(),
            None,
            order,
        )?;
    }
    cx.key_binding("ctrl-t", command, None)
}

/// A symbol as the server names it.
#[derive(Clone, Debug)]
struct Symbol {
    name: String,
    kind: NameKind,
    /// The module or type that has it, or nothing if the server does not say.
    container: String,
    place: Place,
}

/// The server that gave an answer, with the texts that it had of open documents.
#[derive(Clone)]
struct Source {
    server: Serving,
    open: OpenDocuments,
}

/// The list, with the server that it was opened for.
pub(super) struct SymbolSearch {
    server: ServerKey,
    text: String,
    /// The state in which the server was asked about this text last.
    asked: Option<Serving>,
    /// What was found last, with its rows.
    found: Vec<Symbol>,
    rows: Rc<Vec<ChooserRow>>,
    source: Option<Source>,
    /// Whether the rows do not answer the text yet.
    busy: bool,
    /// Whether the first result opens when it comes.
    open_first: bool,
    /// How many there are, or why there are none.
    summary: String,
}

impl SymbolSearch {
    fn new(server: ServerKey) -> Self {
        Self {
            server,
            text: String::new(),
            asked: None,
            found: Vec::new(),
            rows: Rc::default(),
            source: None,
            busy: false,
            open_first: false,
            summary: String::new(),
        }
    }

    /// The name to look for, or nothing.
    fn name(&self) -> &str {
        self.text.trim()
    }

    /// Shows `reason` in place of the rows.
    fn fail(&mut self, reason: String) {
        self.found.clear();
        self.rows = Rc::default();
        self.busy = false;
        self.summary = reason;
    }

    /// Lets the answer wait until the server knows the project.
    fn wait(&mut self) {
        self.busy = !self.name().is_empty();
        self.summary = self.reading();
    }

    fn reading(&self) -> String {
        format!("{} is still reading the project", self.server.name)
    }

    /// Lists what was `found` for `name`, the best matches first.
    fn show(&mut self, name: &str, found: Vec<Symbol>, source: Source, is_partial: bool) {
        let files = found.iter().map(|symbol| &*symbol.place.path);
        let base = listed_from(&source.server.root, files).to_owned();
        let is_cut = found.len() == MAX_RESULTS;
        let (found, rows): (Vec<_>, Vec<_>) = (ranked(name, found).into_iter())
            .map(|(symbol, letters)| {
                let row = row(&symbol, letters, &base);
                (symbol, row)
            })
            .unzip();
        let count = match found.len() {
            0 => "No symbols".to_owned(),
            count if is_cut => format!("The first {}", counted(count, "symbol")),
            count => counted(count, "symbol"),
        };
        self.summary = format!("{count} matching `{name}`");
        if is_partial {
            self.summary = format!("{}; {}", self.summary, self.reading());
        }
        self.found = found;
        self.rows = Rc::new(rows);
        self.source = Some(source);
        self.busy = false;
    }
}

impl Navigation {
    /// The server that finds symbols: the one of the source in front, or of the active
    /// project, or else of another open source. It need not run yet.
    fn symbol_server(&self, shell: &Shell) -> Result<ServerKey, String> {
        let of = |document: &Document| self.servers.server_of(document.id);
        let servers = (shell.active_document().and_then(of).into_iter())
            .chain(iter::once_with(|| self.servers.server_of_project()).flatten())
            .chain(shell.documents().iter().filter_map(of));
        let mut reason = None;
        for server in servers {
            match self.servers.serving(&server, METHOD) {
                Ok(_) | Err(RequestError::Loading(_)) => return Ok(server),
                Err(error) => reason = reason.or(Some(error.to_string())),
            }
        }
        Err(reason.unwrap_or_else(|| "No open project or file has a language server".into()))
    }

    /// Opens the list without a name.
    fn choose_symbol(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let server = (self.symbol_server(cx.shell)).map_err(CommandError::failed)?;
        self.begin_search();
        *self.symbols.borrow_mut() = Some(SymbolSearch::new(server));
        cx.shell.show_view(ViewId::literal(VIEW_SYMBOLS));
        Ok(())
    }

    /// Looks for the symbols that `text` matches. The rows of the former text stay until
    /// the answer comes.
    fn find_symbols(self: &Rc<Self>, text: String, cx: &mut CommandContext<'_>) {
        {
            let mut symbols = self.symbols.borrow_mut();
            let Some(search) = symbols.as_mut().filter(|search| search.text != text) else {
                return;
            };
            search.text = text;
            search.asked = None;
            search.open_first = false;
            if search.name().is_empty() {
                search.fail(String::new());
            } else {
                search.busy = true;
                if search.found.is_empty() {
                    search.summary.clear();
                }
            }
        }
        self.begin_search();
        self.follow_symbols(cx);
    }

    /// Asks the server about the name as soon as it can answer, and once more when it
    /// knows the project better. Starts the server if it does not run.
    fn follow_symbols(self: &Rc<Self>, cx: &mut CommandContext<'_>) {
        if self.pending.borrow().is_some() || !cx.shell.is_view_shown(VIEW_SYMBOLS) {
            return;
        }
        let mut symbols = self.symbols.borrow_mut();
        let Some(search) = symbols.as_mut() else {
            return;
        };
        let server = match self.servers.serving(&search.server, METHOD) {
            Ok(server) => server,
            Err(RequestError::Loading(_)) => {
                self.servers.start(&search.server, cx.shell);
                return search.wait();
            }
            Err(error) => return search.fail(error.to_string()),
        };
        let name = search.name().to_owned();
        if name.is_empty() {
            search.summary = if server.is_loading {
                search.reading()
            } else {
                String::new()
            };
            return;
        }
        if server.is_loading && search.found.is_empty() {
            search.wait();
        }
        let is_due =
            (search.asked.as_ref()).is_none_or(|asked| !server.is_loading && *asked != server);
        if !is_due {
            return;
        }
        search.asked = Some(server.clone());
        let params = WorkspaceSymbolParams {
            query: name.clone(),
            ..WorkspaceSymbolParams::default()
        };
        let params = serde_json::to_value(params).expect("protocol parameters serialize");
        let source = Source {
            open: self.open_documents(Some(server.generation), cx.shell),
            server,
        };
        let (this, serial) = (Rc::clone(self), self.serial.get());
        let reply = move |result, cx: &mut CommandContext<'_>| {
            if serial == this.serial.get() {
                this.pending.take();
                this.show_symbols(&name, source, result, cx);
            }
        };
        let key = &search.server;
        match (self.servers).request_workspace(cx.shell, key, METHOD, params, reply) {
            Ok(request) => *self.pending.borrow_mut() = Some(request),
            Err(error) => search.fail(error.to_string()),
        }
    }

    fn show_symbols(
        &self,
        name: &str,
        source: Source,
        result: Result<Answered, RequestError>,
        cx: &mut CommandContext<'_>,
    ) {
        let opens = {
            let mut symbols = self.symbols.borrow_mut();
            let Some(search) = symbols.as_mut() else {
                return;
            };
            let mut is_partial = source.server.is_loading;
            let found = match result {
                Ok(answer) => {
                    is_partial |= answer.loading.is_some();
                    decode(answer.value)
                }
                Err(RequestError::Loading(_)) => {
                    is_partial = true;
                    Ok(Vec::new())
                }
                Err(error) => Err(error.to_string()),
            };
            match found {
                Ok(found) if found.is_empty() && is_partial => search.wait(),
                Ok(found) => search.show(name, found, source, is_partial),
                Err(error) => search.fail(error),
            }
            let is_listed = !search.busy && !search.found.is_empty();
            is_listed && cx.shell.is_view_shown(VIEW_SYMBOLS) && mem::take(&mut search.open_first)
        };
        if opens && let Err(error) = self.open_symbol(0, cx) {
            cx.shell.report_failure(error.to_string());
        }
    }

    /// Closes the list and opens one of its results, at the line that the server meant.
    fn open_symbol(&self, index: usize, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let chosen = {
            let symbols = self.symbols.borrow();
            symbols.as_ref().and_then(|search| {
                let place = search.found.get(index)?.place.clone();
                Some((place, search.source.clone()?))
            })
        };
        let Some((place, Source { server, open })) = chosen else {
            return Ok(());
        };
        cx.shell.close_dialog();
        let (serial, inbox) = (self.begin_search(), cx.services.inbox());
        let deliver = move |mut files: Vec<FoundFile>| {
            let _ = inbox.post_blocking(Box::new(move |cx| {
                if let Some(navigation) = cx.services.get::<Navigation>()
                    && navigation.serial.get() == serial
                    && let Some(mut file) = files.pop()
                {
                    file.workspace = Some(server.root);
                    navigation.lists.jump(file, cx.shell);
                }
            }));
        };
        (self.files)
            .submit(
                by_file(vec![place]),
                move |places, looked| read_file(places, looked, &open, server.encoding),
                deliver,
            )
            .map_err(|error| CommandError::failed(format!("Cannot read its file: {error}")))
    }
}

/// The symbols in a server's answer, at most [`MAX_RESULTS`]. Those outside files are
/// left out.
fn decode(value: Value) -> Result<Vec<Symbol>, String> {
    let symbol = |name, kind: SymbolKind, container: Option<String>, at: Location| {
        Some(Symbol {
            name,
            kind: name_kind(kind),
            container: container.unwrap_or_default(),
            place: Place::new(path_of(&at.uri)?, at.range),
        })
    };
    let answer: Option<WorkspaceSymbolResponse> = serde_json::from_value(value).map_err(invalid)?;
    Ok(match answer {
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
    })
}

/// Orders what matches `text` by how well its name does, with the positions
/// of the letters that match. A server can name the same place twice.
fn ranked(text: &str, found: Vec<Symbol>) -> Vec<(Symbol, Vec<usize>)> {
    // The server also understands a path, and signs that widen the search.
    let name = (text.rsplit("::").next().unwrap_or(text)).trim_end_matches(['#', '*', '!']);
    let atom = Atom::new(
        name,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
        false,
    );
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut places = HashSet::new();
    let mut ranked: Vec<_> = found
        .into_iter()
        .filter(|found| places.insert((found.place.path.clone(), found.place.range.start)))
        .map(|found| {
            let (mut letters, mut buffer) = (Vec::new(), Vec::new());
            let label = Utf32Str::new(&found.name, &mut buffer);
            let score = atom.indices(label, &mut matcher, &mut letters);
            letters.sort_unstable();
            letters.dedup();
            let letters: Vec<_> = letters.into_iter().map(|letter| letter as usize).collect();
            (score, found, letters)
        })
        .collect();
    ranked.sort_by_cached_key(|(score, found, _)| {
        (
            Reverse(*score),
            found.name.len(),
            !found.name.starts_with(name),
        )
    });
    (ranked.into_iter())
        .map(|(_, found, letters)| (found, letters))
        .collect()
}

fn row(found: &Symbol, letters: Vec<usize>, base: &Path) -> ChooserRow {
    let Place { path, range, .. } = &found.place;
    let file = path.strip_prefix(base).unwrap_or(path);
    ChooserRow {
        label: found.name.clone(),
        letters,
        note: found.container.clone(),
        detail: format!("{}:{}", file.display(), range.start.line + 1),
        kind: Some(RowKind::Name(found.kind)),
        ..ChooserRow::default()
    }
}

/// Shows the list over the window.
struct SymbolsView(Rc<Navigation>);

impl DocumentObserver for SymbolsView {
    /// Every event of a server ends in such a call.
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        self.0.follow_symbols(cx);
    }
}

impl ViewProvider for SymbolsView {
    fn content(&self, _: &Shell) -> ViewContent {
        let symbols = self.0.symbols.borrow();
        let Some(search) = symbols.as_ref() else {
            return ViewContent::Chooser(ChooserModel::default());
        };
        let help = "Type a part of a name; module::name narrows to a module";
        let summary = search.summary.clone();
        // In place of the rows it stands only once.
        let (empty_hint, summary) = if search.name().is_empty() {
            (help.into(), summary)
        } else if summary.is_empty() {
            ("Searching…".into(), summary)
        } else if search.rows.is_empty() {
            (summary, String::new())
        } else {
            (String::new(), summary)
        };
        ViewContent::Chooser(ChooserModel {
            placeholder: "Part of the name of a function, type or other item".into(),
            rows: search.rows.clone(),
            busy: search.busy,
            empty_hint,
            summary,
            commands: Vec::new(),
            action: None,
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(text) => {
                self.0.find_symbols(text, cx);
                Ok(())
            }
            ViewEvent::RowActivate(index) => self.0.open_symbol(index, cx),
            ViewEvent::InputSubmitted(_) => {
                if let Some(search) = self.0.symbols.borrow_mut().as_mut()
                    && search.busy
                {
                    search.open_first = true;
                    return Ok(());
                }
                self.0.open_symbol(0, cx)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::{Position, Range};

    use super::*;

    #[test]
    fn better_matches_come_first_and_each_place_once() {
        let found = |name: &str, line| {
            let start = Position::new(line, 0);
            Symbol {
                name: name.into(),
                kind: NameKind::Other,
                container: String::new(),
                place: Place::new("/work/src/lib.rs".into(), Range::new(start, start)),
            }
        };
        let names = [
            ("reshelled", 1),
            ("ShellRequest", 2),
            ("Shell", 3),
            ("shell", 4),
            ("Shell", 3),
            ("SomeHelper", 5),
        ];
        let found: Vec<_> = (names.iter())
            .map(|(name, line)| found(name, *line))
            .collect();
        for text in ["shell", "model::shell", "shell#"] {
            let ranked = ranked(text, found.clone());
            let names: Vec<_> = ranked.iter().map(|(found, _)| &*found.name).collect();
            assert_eq!(
                names,
                ["shell", "Shell", "ShellRequest", "reshelled", "SomeHelper"],
                "{text}"
            );
            assert_eq!(ranked[1].1, [0, 1, 2, 3, 4]);
        }
    }
}
