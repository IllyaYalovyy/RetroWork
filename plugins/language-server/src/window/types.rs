//! A pane with the types that the code of a function leaves out.
//!
//! While the pane is on screen, it is about the function at the caret. It lists the
//! lines about which the language server knows more than they say, with that put
//! into them. The source itself stays as it is.

use std::{
    cell::RefCell,
    ops::Range,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use lsp_types::{
    InlayHint, InlayHintKind, InlayHintLabel, InlayHintParams, Position, SymbolKind,
    TextDocumentIdentifier,
    request::{InlayHintRequest, Request as _},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CodeLine, CodeMark, CommandContext, CommandDefinition,
    CommandError, CommandId, DocumentId, DocumentObserver, Followed, MenuContext, MenuId, RowKind,
    Shell, TextPoint, TreeModel, TreeNode, ViewContent, ViewEvent, ViewId, ViewLocation,
    ViewProvider,
};
use ropey::{LineType, Rope};
use serde_json::{Value, json};

use crate::{
    COMMAND_TYPES, LanguageServers, MAX_RESULTS, MENU_CODE, RequestError, RequestHandle,
    VIEW_TYPES as VIEW,
    text::{self, Encoding},
    window::{
        CONTEXT_CODE_ORDER,
        navigation::served,
        outline::name_kind,
        source::Source,
        symbols::{self, Symbol},
    },
};

const METHOD: &str = InlayHintRequest::METHOD;
/// How long the text and the caret rest before the server is asked.
const REST: Duration = Duration::from_millis(150);

const PURPOSE: &str = "its types";
const ASKING: &str = "Asking the language server…";
const NO_FUNCTION: &str = "Put the caret into a function to see its types";
const NOTHING: &str = "The code names all of its types.";

/// The id of the row that names the function.
const FUNCTION: &str = "function";

/// Registers the pane and the command that shows it.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let types = Rc::new_cyclic(|this| Types {
        this: this.clone(),
        servers: Rc::clone(&servers),
        state: RefCell::default(),
    });
    let view = ViewId::literal(VIEW);
    cx.observe_documents(types.clone());
    cx.view(view.clone(), "Types", ViewLocation::Right, 11, types)?;
    cx.view_on_demand(&view)?;
    let (command, title) = (CommandId::literal(COMMAND_TYPES), "Show Types");
    let definition = CommandDefinition::new(command.clone(), title, |cx| {
        cx.shell.show_view(ViewId::literal(VIEW));
        Ok(())
    });
    cx.register_command(
        definition
            // While the server starts or loads, the pane waits for it.
            .available_when(move |shell, _, _| served(&servers, shell, METHOD))
            .in_context_when_available(),
    )?;
    cx.command_keywords(&command, &["inferred", "inlay", "hints", "lifetimes"])?;
    let menu = MenuId::literal(MENU_CODE);
    cx.menu_item(menu, "types", title, command.clone(), None, 3)?;
    let order = CONTEXT_CODE_ORDER + 3;
    cx.context_menu_item(
        MenuContext::Editor,
        "types",
        title,
        command.clone(),
        None,
        order,
    )?;
    cx.key_binding("ctrl-alt-t", command, None)
}

/// The declarations of a file and the one that the pane is about.
struct Functions {
    symbols: Vec<Symbol>,
    /// The innermost function around the caret.
    at: Option<usize>,
}

impl Functions {
    fn new(symbols: Vec<Symbol>, caret: Position) -> Self {
        let at = Self::around(&symbols, caret);
        Self { symbols, at }
    }

    fn around(symbols: &[Symbol], caret: Position) -> Option<usize> {
        let is_function = |symbol: &Symbol| {
            matches!(
                symbol.kind,
                SymbolKind::FUNCTION | SymbolKind::METHOD | SymbolKind::CONSTRUCTOR
            )
        };
        (symbols.iter().enumerate())
            .filter(|(_, symbol)| is_function(symbol))
            .filter(|(_, symbol)| symbol.range.start <= caret && caret <= symbol.range.end)
            .max_by_key(|(_, symbol)| (symbol.depth, symbol.range.start))
            .map(|(index, _)| index)
    }

    /// Whether the same function is around `caret`.
    fn holds_at(&self, caret: Position) -> bool {
        Self::around(&self.symbols, caret) == self.at
    }

    fn function(&self) -> Option<&Symbol> {
        self.symbols.get(self.at?)
    }
}

/// A line of the function with what the code does not say put into it.
#[derive(Debug, PartialEq)]
struct TypedLine {
    /// Counted from one.
    number: usize,
    text: String,
    /// The bytes of `text` that the source does not have.
    added: Vec<Range<usize>>,
    /// Where the first of them belongs in the source.
    place: TextPoint,
}

/// What the pane shows about a source: a function with its lines, or why it cannot
/// show any.
struct Answer {
    source: Source,
    known: Result<(Functions, Vec<TypedLine>), String>,
}

enum Step {
    /// The server is asked at this time.
    Rest(Instant),
    Asked(RequestHandle),
}

/// A place that the pane is to be about.
struct Question {
    source: Source,
    caret: Position,
    /// What the server said first. Now it is asked about one of these.
    functions: Option<Functions>,
    step: Step,
}

#[derive(Default)]
struct State {
    question: Option<Question>,
    answer: Option<Answer>,
}

struct Types {
    this: Weak<Self>,
    servers: Rc<LanguageServers>,
    state: RefCell<State>,
}

impl Types {
    /// Forgets the question that is not answered yet.
    fn withdraw(&self, state: &mut State) {
        let question = state.question.take();
        if let Some(Step::Asked(request)) = question.map(|question| question.step) {
            self.servers.cancel(&request);
        }
    }

    /// Asks the server about `document`. `take` gets the answer, unless the question
    /// was withdrawn.
    fn ask(
        &self,
        shell: &Shell,
        document: DocumentId,
        method: &str,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        take: fn(&Self, &mut State, Value, &Shell),
    ) -> Result<Step, RequestError> {
        let this = self.this.clone();
        let sent = (self.servers).probe(shell, document, method, params, move |result, cx| {
            let Some(this) = this.upgrade() else { return };
            let mut state = this.state.borrow_mut();
            match result {
                Ok(value) => take(&this, &mut state, value, cx.shell),
                Err(error) => this.refused(&mut state, error),
            }
        });
        match sent {
            Err(RequestError::Busy(_)) => Ok(Step::Rest(Instant::now() + REST)),
            sent => sent.map(Step::Asked),
        }
    }

    /// Takes an error in place of an answer. A server that was interrupted or that
    /// just started is asked again.
    fn refused(&self, state: &mut State, error: RequestError) {
        let Some(question) = &mut state.question else {
            return;
        };
        if matches!(
            error,
            RequestError::Outdated | RequestError::Loading(_) | RequestError::TimedOut(_)
        ) {
            question.functions = None;
            question.step = Step::Rest(Instant::now() + REST);
        } else {
            self.answer(state, Err(error.to_string()));
        }
    }

    /// Ends the question with what the pane shows from now on.
    fn answer(&self, state: &mut State, known: Result<(Functions, Vec<TypedLine>), String>) {
        if let Some(Question { source, .. }) = state.question.take() {
            state.answer = Some(Answer { source, known });
        }
    }

    /// Takes the declarations of the file, and asks about the function at the caret.
    fn take_symbols(&self, state: &mut State, symbols: Value, shell: &Shell) {
        let Some(question) = &mut state.question else {
            return;
        };
        let Ok(symbols) = symbols::decode(symbols, &question.source.path) else {
            let reason = "The server sent invalid document symbols";
            return self.answer(state, Err(reason.into()));
        };
        let functions = Functions::new(symbols, question.caret);
        let Some(range) = functions.function().map(|function| function.range) else {
            return self.answer(state, Ok((functions, Vec::new())));
        };
        let params = |text_document| {
            json!(InlayHintParams {
                work_done_progress_params: Default::default(),
                text_document,
                range,
            })
        };
        let document = question.source.document;
        match self.ask(shell, document, METHOD, params, Self::take_types) {
            Ok(step) => {
                question.functions = Some(functions);
                question.step = step;
            }
            Err(error) => self.refused(state, error),
        }
    }

    /// Takes what the code of the function leaves out.
    fn take_types(&self, state: &mut State, hints: Value, shell: &Shell) {
        let Some(question) = &mut state.question else {
            return;
        };
        let document = question.source.document;
        let session = (shell.document(document))
            .and_then(|document| document.provider.analysis_session())
            .filter(|session| session.revision() == question.source.revision);
        let (Some(functions), Some(session)) = (question.functions.take(), session) else {
            return self.refused(state, RequestError::Outdated);
        };
        let known = match serde_json::from_value::<Option<Vec<InlayHint>>>(hints) {
            Ok(hints) => {
                let encoding = self.servers.encoding(document);
                let lines = typed_lines(hints.unwrap_or_default(), &session.text(), encoding);
                Ok((functions, lines))
            }
            Err(_) => Err("The server sent invalid types".into()),
        };
        self.answer(state, known);
    }
}

impl DocumentObserver for Types {
    fn documents_changed(&self, shell: &Shell) {
        let target = (shell.is_view_shown(VIEW))
            .then(|| Source::active(&self.servers, shell, METHOD, PURPOSE).ok())
            .flatten();
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some((source, session)) = target else {
            self.withdraw(state);
            state.answer = None;
            return;
        };
        let document = source.document;
        let encoding = self.servers.encoding(document);
        let caret = text::position(&session.text(), session.cursor(), encoding);
        let holds = |functions: &Functions| functions.holds_at(caret);
        if (state.answer.as_ref()).is_some_and(|answer| {
            answer.source == source && (answer.known.as_ref()).map_or(true, |(all, _)| holds(all))
        }) {
            return self.withdraw(state);
        }
        if (state.question.as_ref()).is_none_or(|question| {
            question.source != source
                || (question.caret != caret && !question.functions.as_ref().is_some_and(holds))
        }) {
            self.withdraw(state);
            state.question = Some(Question {
                source,
                caret,
                functions: None,
                step: Step::Rest(Instant::now() + REST),
            });
        }
        let Some(question) = &mut state.question else {
            return;
        };
        let Step::Rest(until) = question.step else {
            return;
        };
        if Instant::now() >= until {
            let (method, params) = (symbols::METHOD, symbols::params);
            match self.ask(shell, document, method, params, Self::take_symbols) {
                Ok(step) => question.step = step,
                Err(error) => return self.refused(state, error),
            }
        }
        if let Some(Question {
            step: Step::Rest(until),
            ..
        }) = &state.question
        {
            self.servers.wake_observers_at(document, *until);
        }
    }
}

/// Puts `hints` into the lines of `text` that they belong to. The names of
/// parameters are left out: they are no types, and Signature Help shows them.
fn typed_lines(hints: Vec<InlayHint>, text: &Rope, encoding: Encoding) -> Vec<TypedLine> {
    let mut hints: Vec<_> = (hints.into_iter().take(MAX_RESULTS))
        .filter(|hint| hint.kind != Some(InlayHintKind::PARAMETER))
        .filter_map(|hint| Some((encoding.offset(text, hint.position)?, hint)))
        .collect();
    hints.sort_by_key(|(offset, _)| *offset);
    let row = |offset: usize| text.byte_to_line_idx(offset, LineType::LF_CR);
    (hints.chunk_by(|(one, _), (next, _)| row(*one) == row(*next)))
        .map(|hints| {
            let first = hints[0].0;
            let line = text::line_content(text, row(first)).to_string();
            let mut typed = TypedLine {
                number: row(first) + 1,
                text: String::new(),
                added: Vec::new(),
                place: text::point_at(text, first),
            };
            let mut copied = line.len() - line.trim_start().len();
            for (offset, hint) in hints {
                let at = offset - text::line_start(text, first);
                typed
                    .text
                    .push_str(line.get(copied..at).unwrap_or_default());
                copied = copied.max(at);
                typed.add(hint);
            }
            typed.text.push_str(&line[copied..]);
            typed
        })
        .collect()
}

impl TypedLine {
    /// Appends what `hint` says.
    fn add(&mut self, hint: &InlayHint) {
        if hint.padding_left == Some(true) {
            self.text.push(' ');
        }
        let start = self.text.len();
        match &hint.label {
            InlayHintLabel::String(label) => self.text.push_str(label),
            InlayHintLabel::LabelParts(parts) => {
                self.text
                    .extend(parts.iter().map(|part| part.value.as_str()));
            }
        }
        self.added.push(start..self.text.len());
        if hint.padding_right == Some(true) {
            self.text.push(' ');
        }
    }

    fn row(&self) -> TreeNode {
        let marks = self.added.iter().map(|range| CodeMark {
            range: range.clone(),
            replacement: None,
        });
        TreeNode {
            code: Some(CodeLine {
                number: self.number,
                marks: marks.collect(),
                is_annotated: true,
            }),
            ..TreeNode::leaf(self.number.to_string(), &self.text)
        }
    }
}

fn hint(text: impl Into<String>) -> ViewContent {
    ViewContent::Tree(TreeModel {
        empty_hint: text.into(),
        ..TreeModel::default()
    })
}

impl ViewProvider for Types {
    fn content(&self, shell: &Shell) -> ViewContent {
        let (source, session) = match Source::active(&self.servers, shell, METHOD, PURPOSE) {
            Ok(target) => target,
            Err(reason) => return hint(reason),
        };
        let state = self.state.borrow();
        // The lines of the text before stay until those of the present one come.
        let known = (state.answer.as_ref())
            .filter(|answer| answer.source.path == source.path)
            .map(|answer| answer.known.as_ref());
        let (functions, lines) = match known {
            Some(Ok(known)) => known,
            Some(Err(reason)) => return hint(reason),
            None => return hint(ASKING),
        };
        let Some(function) = functions.function() else {
            return hint(NO_FUNCTION);
        };
        let caret = session.cursor();
        let selected = lines.iter().rfind(|line| line.number <= caret.line);
        let mut rows: Vec<_> = lines.iter().map(TypedLine::row).collect();
        if rows.is_empty() {
            rows.push(TreeNode::leaf("nothing", NOTHING).of_kind(RowKind::Message));
        }
        let function = TreeNode {
            detail: function.detail.clone(),
            children: rows,
            expanded: true,
            ..TreeNode::leaf(FUNCTION, &function.name)
        }
        .of_kind(RowKind::Name(name_kind(function.kind)));
        ViewContent::Tree(TreeModel {
            roots: vec![function],
            selected: Some(selected.map_or(FUNCTION.into(), |line| line.number.to_string())),
            follows: Some(Followed::Caret(caret)),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (ViewEvent::TreeSelect(row) | ViewEvent::TreeActivate(row)) = event else {
            return Ok(());
        };
        let state = self.state.borrow();
        let Some(answer) = &state.answer else {
            return Ok(());
        };
        let Ok((functions, lines)) = &answer.known else {
            return Ok(());
        };
        let place = if row == FUNCTION {
            functions.function().map(|function| {
                let session = (cx.shell.document(answer.source.document))
                    .and_then(|document| document.provider.analysis_session());
                let text = session.map(|session| session.text());
                let encoding = self.servers.encoding(answer.source.document);
                text::point(text.as_ref(), function.selection.start, encoding)
            })
        } else {
            let line = lines.iter().find(|line| line.number.to_string() == row);
            line.map(|line| line.place)
        };
        if let Some(place) = place {
            retrowork_editor::open_source(cx.shell, &answer.source.path, place);
        }
        Ok(())
    }
}
