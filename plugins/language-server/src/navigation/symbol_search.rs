//! The list of Go to Symbol, which typing a part of a name narrows.

use std::{cmp::Reverse, collections::HashSet, path::PathBuf, rc::Rc, sync::Arc};

use nucleo::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use retrowork_platform::{
    ChooserModel, ChooserRow, CommandContext, CommandError, DocumentId, RowKind, Shell, TextPoint,
    ViewContent, ViewEvent, ViewId, ViewProvider, document_session::DocumentSession,
};

use super::{Answer, Navigation, Query, active_session, outdated, outdated_search};
use crate::{
    LanguageServers, VIEW_SYMBOLS,
    found::{self, Found},
};

/// The list, with the source and the server that it was opened for.
pub(super) struct SymbolSearch {
    document: DocumentId,
    path: PathBuf,
    generation: Option<u64>,
    text: String,
    /// What was found last, with its rows.
    found: Vec<Found>,
    rows: Rc<Vec<ChooserRow>>,
    source: Option<Arc<Answer>>,
    /// Whether the answer for the typed name is still to come.
    busy: bool,
    /// Whether the first result opens when it comes.
    open_first: bool,
    /// How many there are, or why there are none.
    summary: String,
}

impl SymbolSearch {
    /// Shows `reason` in place of the rows.
    pub(super) fn fail(&mut self, reason: String) {
        self.found.clear();
        self.rows = Rc::default();
        self.busy = false;
        self.summary = reason;
    }
}

/// The source whose server finds symbols: the one in front, or else another
/// open one.
fn asked_source(
    servers: &LanguageServers,
    shell: &Shell,
) -> Result<(DocumentId, DocumentSession), String> {
    let method = Query::WorkspaceSymbols.method();
    let check = |document: DocumentId| {
        servers
            .check(document, method)
            .map_err(|error| error.to_string())
    };
    let active = active_session(shell).map_err(|error| error.to_string());
    let active = active.and_then(|(document, session)| {
        check(document)?;
        Ok((document, session))
    });
    active.or_else(|reason| {
        (shell.documents().iter())
            .find_map(|document| {
                let session = document.provider.analysis_session()?;
                check(document.id).ok()?;
                Some((document.id, session))
            })
            .ok_or(reason)
    })
}

impl Navigation {
    pub(super) fn can_find_symbols(&self, shell: &Shell) -> Result<(), String> {
        asked_source(&self.servers, shell).map(drop)
    }

    /// Opens the list without a name.
    pub(super) fn choose_symbol(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (document, session) =
            asked_source(&self.servers, cx.shell).map_err(CommandError::failed)?;
        self.begin_search();
        *self.symbols.borrow_mut() = Some(SymbolSearch {
            document,
            path: session.path(),
            generation: self.servers.generation(document),
            text: String::new(),
            found: Vec::new(),
            rows: Rc::default(),
            source: None,
            busy: false,
            open_first: false,
            summary: String::new(),
        });
        cx.shell.show_view(ViewId::literal(VIEW_SYMBOLS));
        Ok(())
    }

    /// Asks for the symbols that `text` matches. The rows of the former text
    /// stay until the answer comes.
    fn find_symbols(self: &Rc<Self>, text: String, cx: &mut CommandContext<'_>) {
        let (document, path, generation, name) = {
            let mut symbols = self.symbols.borrow_mut();
            let Some(search) = symbols.as_mut().filter(|search| search.text != text) else {
                return;
            };
            search.text = text;
            search.open_first = false;
            let name = search.text.trim().to_owned();
            if name.is_empty() {
                search.fail(String::new());
            } else {
                search.busy = true;
            }
            (
                search.document,
                search.path.clone(),
                search.generation,
                name,
            )
        };
        self.begin_search();
        if name.is_empty() {
            return;
        }
        let session = cx
            .shell
            .document(document)
            .and_then(|doc| doc.provider.analysis_session())
            .filter(|session| {
                session.path() == path && self.servers.generation(document) == generation
            });
        let query = Query::WorkspaceSymbols;
        let asked = match session {
            Some(session) => self.ask(query, document, session, TextPoint::default(), name, cx),
            None => Err(CommandError::failed(outdated_search(query))),
        };
        if let Err(error) = asked
            && let Some(search) = self.symbols.borrow_mut().as_mut()
        {
            search.fail(error.to_string());
        }
    }

    /// Lists what was found, the best matches first.
    pub(super) fn show_symbols(
        &self,
        answer: Answer,
        found: Vec<Found>,
        cx: &mut CommandContext<'_>,
    ) {
        let open_first = {
            let mut symbols = self.symbols.borrow_mut();
            let Some(search) = symbols.as_mut() else {
                return;
            };
            let base = found::common_folder(&answer.root, &found);
            let (found, rows) = ranked(&answer.subject, found)
                .into_iter()
                .map(|(found, letters)| {
                    let row = row(&found, letters, &base);
                    (found, row)
                })
                .unzip();
            search.found = found;
            search.rows = Rc::new(rows);
            search.busy = false;
            search.summary = answer.query.summary(search.found.len(), &answer.subject);
            search.source = Some(Arc::new(answer));
            std::mem::take(&mut search.open_first) && !search.found.is_empty()
        };
        if open_first && let Err(error) = self.open_symbol(0, cx) {
            cx.shell.set_status(error.to_string());
        }
    }

    /// Closes the list and opens one of its results.
    fn open_symbol(&self, index: usize, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let query = Query::WorkspaceSymbols;
        let chosen = {
            let symbols = self.symbols.borrow();
            (symbols.as_ref()).and_then(|search| {
                let found = search.found.get(index)?.clone();
                Some((found, search.source.clone()?))
            })
        };
        let Some((found, source)) = chosen else {
            return Ok(());
        };
        cx.shell.close_dialog();
        self.cancel_jump();
        if !source.is_current(&self.servers, cx.shell) {
            return Err(CommandError::failed(outdated_search(query)));
        }
        let refusal = outdated(&found, query);
        if !found.is_current(cx.shell) {
            return Err(CommandError::failed(refusal));
        }
        self.open(&found, refusal, Some(source), true, cx.shell);
        Ok(())
    }
}

/// Orders what matches `text` by how well its name does, with the positions
/// of the letters that match. A server can name the same place twice.
fn ranked(text: &str, found: Vec<Found>) -> Vec<(Found, Vec<usize>)> {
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
        .filter(|found| places.insert((found.file.clone(), found.position)))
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
        let is_same_case = found.name.starts_with(name);
        (Reverse(*score), found.name.len(), !is_same_case)
    });
    (ranked.into_iter())
        .map(|(_, found, letters)| (found, letters))
        .collect()
}

fn row(found: &Found, letters: Vec<usize>, base: &std::path::Path) -> ChooserRow {
    let file = found.file.strip_prefix(base).unwrap_or(&found.file);
    let symbol = found.symbol.clone();
    ChooserRow {
        label: found.name.clone(),
        letters,
        note: (symbol.as_ref()).map_or_else(String::new, |symbol| symbol.container.clone()),
        detail: format!("{}:{}", file.display(), found.position.line + 1),
        kind: symbol.map(|symbol| RowKind::Name(symbol.kind)),
        ..ChooserRow::default()
    }
}

/// Shows the list over the window.
pub(crate) struct SymbolsView(pub(crate) Rc<Navigation>);

impl ViewProvider for SymbolsView {
    fn content(&self, _: &Shell) -> ViewContent {
        let symbols = self.0.symbols.borrow();
        let Some(search) = symbols.as_ref() else {
            return ViewContent::Chooser(ChooserModel::default());
        };
        ViewContent::Chooser(ChooserModel {
            placeholder: "Part of the name of a function, type or other item".into(),
            rows: search.rows.clone(),
            busy: search.busy,
            empty_hint: if search.busy {
                "Searching…".into()
            } else if search.text.trim().is_empty() {
                "Type a part of a name; module::name narrows to a module".into()
            } else {
                search.summary.clone()
            },
            summary: search.summary.clone(),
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
                let mut symbols = self.0.symbols.borrow_mut();
                let Some(search) = symbols.as_mut() else {
                    return Ok(());
                };
                if search.busy {
                    search.open_first = true;
                    return Ok(());
                }
                drop(symbols);
                self.0.open_symbol(0, cx)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::Position;

    use super::*;
    use crate::{found::Seen, text::Encoding};

    #[test]
    fn better_matches_come_first_and_each_place_once() {
        let found = |name: &str, line| Found {
            name: name.into(),
            kind: String::new(),
            symbol: None,
            file: "/work/src/lib.rs".into(),
            position: Position::new(line, 0),
            encoding: Encoding::Utf16,
            seen: Seen::Unknown,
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
