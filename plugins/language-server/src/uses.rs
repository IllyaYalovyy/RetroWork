//! Shows in the review in front where the function around the caret is used.
//! A change to the function may concern this code, although nothing in it
//! changed.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyIncomingCallsParams, CallHierarchyItem, Location,
    Position, ReferenceContext, ReferenceParams, SymbolKind, TextDocumentIdentifier,
    TextDocumentPositionParams, Uri,
    request::{
        CallHierarchyIncomingCalls, CallHierarchyPrepare, GotoDeclaration, GotoImplementation,
        References, Request as _,
    },
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    Document, DocumentId, MenuContext, MenuId, Shell, Tone,
    review::{FileLine, ReviewEvent, ReviewUse, ReviewUses},
};
use serde_json::{Value, json};

use crate::{
    CONTEXT_GO_ORDER, LanguageServers, MAX_RESULTS, MENU_GO, RequestHandle,
    navigation::{
        MAX_CALL_ITEMS, active_session, available, decode_list, decode_reply, decode_targets,
    },
    servers::path_of,
    symbols::{self, Symbol},
    text,
};

/// Shows in the review where the function around the caret is used, or what
/// is selected (Go > Show Uses in Review).
pub const COMMAND_REVIEW_USES: &str = "language-server.review-uses";

const TITLE: &str = "Show Uses in Review";

/// Registers the command, which menus have only while a review is in front.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let search = Rc::new(UseSearch {
        servers: Rc::clone(&servers),
        serial: Cell::new(0),
        pending: RefCell::default(),
    });
    let command = || CommandId::literal(COMMAND_REVIEW_USES);
    cx.register_command(
        CommandDefinition::new(command(), TITLE, move |cx| search.start(cx))
            .available_when(move |shell, _, _| {
                review_in_front(shell).map_err(|error| error.to_string())?;
                available(&servers, shell, References::METHOD)
            })
            .hide_when_unavailable(),
    )?;
    let order = 20;
    cx.menu_item(
        MenuId::literal(MENU_GO),
        "review-uses",
        TITLE,
        command(),
        None,
        order,
    )?;
    cx.context_menu_item(
        MenuContext::Editor,
        "review-uses",
        TITLE,
        command(),
        None,
        CONTEXT_GO_ORDER + order,
    )?;
    cx.command_keywords(&command(), &["callers", "references"])?;
    cx.key_binding("ctrl-f12", command(), None)
}

fn review_in_front(shell: &Shell) -> Result<&Document, CommandError> {
    (shell.front_document())
        .filter(|document| document.provider.is_review())
        .ok_or_else(|| CommandError::failed("Open a review of changed files first"))
}

/// Finds the uses with one request after another.
struct UseSearch {
    servers: Rc<LanguageServers>,
    /// Counts the searches. What an older one still gets is dropped.
    serial: Cell<u64>,
    pending: RefCell<Option<RequestHandle>>,
}

/// What a search is about.
struct Question {
    serial: u64,
    review: DocumentId,
    /// The file of the review that the user is in, and where.
    document: DocumentId,
    asked: FileLine,
    /// The name to look for, and its place.
    name: String,
    position: Position,
}

/// What a search found about a function, and what it still has to ask.
struct Calls {
    definition: FileLine,
    /// The last one is next.
    steps: Vec<Step>,
    uses: Vec<ReviewUse>,
    /// Whether something outside the project declares the function. Calls that
    /// go through that are not searched for.
    declared_outside: bool,
}

/// A question about a function.
enum Step {
    /// Where it is declared, which is elsewhere if it implements something.
    Declaration,
    /// What implements it.
    Implementations,
    /// Which functions the name at a place stands for.
    Functions(Uri, Position),
    Callers(CallHierarchyItem),
}

impl UseSearch {
    /// Looks for the uses of the selected name, or else of the function, the
    /// type or the field that the caret is in.
    fn start(self: &Rc<Self>, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let review = review_in_front(cx.shell)?.id;
        let (document, session) = active_session(cx.shell)?;
        if let Some(previous) = self.pending.take() {
            self.servers.cancel(&previous);
        }
        self.serial.set(self.serial.get() + 1);
        let (text, cursor) = (session.text(), session.cursor());
        let encoding = self.servers.encoding(document);
        let asked = FileLine {
            file: session.path(),
            line: cursor.line - 1,
        };
        let question = Question {
            serial: self.serial.get(),
            review,
            document,
            asked,
            name: String::new(),
            position: Position::default(),
        };
        let selected = session.selection().unwrap_or_default();
        let name = text::word_at(&text, text::point_at(&text, selected.start));
        if !selected.is_empty() && text.slice(selected.clone()) == name.as_str() {
            let position = text::position_at(&text, selected.start, encoding);
            self.find(
                Question {
                    name,
                    position,
                    ..question
                },
                cx,
            );
            return Ok(());
        }
        let path = question.asked.file.clone();
        let line = text::position(&text, cursor, encoding).line;
        cx.shell.set_status("Looking for uses…");
        self.ask(
            question,
            symbols::METHOD,
            symbols::params,
            move |value| {
                let symbols = symbols::decode(value, &path).map_err(|error| error.to_string())?;
                Ok(symbol_at(symbols, line).into_iter().collect())
            },
            cx,
            |this, question, symbol, cx| match symbol.into_iter().next() {
                Some(Symbol {
                    name,
                    selection: position,
                    ..
                }) => {
                    this.find(
                        Question {
                            name,
                            position,
                            ..question
                        },
                        cx,
                    );
                }
                None => cx
                    .shell
                    .set_status("There is no function or type around the caret"),
            },
        );
        Ok(())
    }

    /// Sends a request about the document of `question`. `then` goes on with
    /// what `decode` makes of the answer.
    fn ask<T>(
        self: &Rc<Self>,
        question: Question,
        method: &str,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        decode: impl FnOnce(Value) -> Result<Vec<T>, String> + 'static,
        cx: &mut CommandContext<'_>,
        then: impl FnOnce(&Rc<Self>, Question, Vec<T>, &mut CommandContext<'_>) + 'static,
    ) {
        let this = Rc::clone(self);
        let document = question.document;
        let reply = move |result, cx: &mut CommandContext<'_>| {
            if question.serial != this.serial.get() {
                return;
            }
            this.pending.take();
            match decode_reply(result, decode) {
                Ok(values) => then(&this, question, values, cx),
                Err(error) => report(&error, cx),
            }
        };
        let request =
            (self.servers).request_with_loading(cx.shell, document, method, params, reply);
        match request {
            Ok(handle) => *self.pending.borrow_mut() = Some(handle),
            Err(error) => report(&error.to_string(), cx),
        }
    }

    /// Like `ask`, but takes a request that the server does not offer for one
    /// that found nothing.
    fn ask_if_known<T>(
        self: &Rc<Self>,
        question: Question,
        method: &str,
        params: impl FnOnce(TextDocumentIdentifier) -> Value,
        decode: impl FnOnce(Value) -> Result<Vec<T>, String> + 'static,
        cx: &mut CommandContext<'_>,
        then: impl FnOnce(&Rc<Self>, Question, Vec<T>, &mut CommandContext<'_>) + 'static,
    ) {
        if self.servers.check(question.document, method).is_ok() {
            self.ask(question, method, params, decode, cx, then);
        } else {
            then(self, question, Vec::new(), cx);
        }
    }

    /// Looks for the calls of a function, and for the uses of anything else.
    fn find(self: &Rc<Self>, question: Question, cx: &mut CommandContext<'_>) {
        cx.shell
            .set_status(format!("Looking for uses of `{}`…", question.name));
        let method = CallHierarchyPrepare::METHOD;
        if self.servers.check(question.document, method).is_err() {
            return self.find_references(question, cx);
        }
        let position = question.position;
        self.ask(
            question,
            method,
            move |document| place_in(document, position),
            decode_list::<CallHierarchyItem>,
            cx,
            |this, question, mut items, cx| {
                items.truncate(MAX_CALL_ITEMS);
                let definition = (items.first())
                    .and_then(|item| file_line(&item.uri, item.selection_range.start));
                let Some(definition) = definition else {
                    return this.find_references(question, cx);
                };
                let mut steps: Vec<_> = items.into_iter().map(Step::Callers).collect();
                steps.push(Step::Declaration);
                let calls = Calls {
                    definition,
                    steps,
                    uses: Vec::new(),
                    declared_outside: false,
                };
                this.next_step(question, calls, cx);
            },
        );
    }

    /// Asks what is still open about a function, then shows its uses.
    fn next_step(
        self: &Rc<Self>,
        question: Question,
        mut calls: Calls,
        cx: &mut CommandContext<'_>,
    ) {
        let position = question.position;
        let space = MAX_RESULTS.saturating_sub(calls.uses.len());
        match calls.steps.pop() {
            None if calls.uses.is_empty() && calls.declared_outside => {
                cx.shell.set_status(format!(
                    "Nothing calls `{}` directly. It implements a function from outside this project",
                    question.name
                ));
            }
            None => self.show(question, calls.definition, calls.uses, cx),
            Some(Step::Declaration) => self.ask_if_known(
                question,
                GotoDeclaration::METHOD,
                move |document| place_in(document, position),
                decode_targets,
                cx,
                |this, question, targets, cx| {
                    let declared = targets.into_iter().next().and_then(|(uri, start)| {
                        let place = file_line(&uri, start)?;
                        (place != calls.definition).then_some((place.file, uri, start))
                    });
                    match declared {
                        None => calls.steps.push(Step::Implementations),
                        Some((file, uri, start)) => {
                            let root = this.servers.root(question.document);
                            if root.is_some_and(|root| file.starts_with(root)) {
                                calls.steps.push(Step::Functions(uri, start));
                            } else {
                                calls.declared_outside = true;
                            }
                        }
                    }
                    this.next_step(question, calls, cx);
                },
            ),
            Some(Step::Implementations) => self.ask_if_known(
                question,
                GotoImplementation::METHOD,
                move |document| place_in(document, position),
                decode_targets,
                cx,
                move |this, question, targets, cx| {
                    let places = (targets.iter())
                        .filter_map(|(uri, start)| file_line(uri, *start))
                        .filter(|place| *place != calls.definition)
                        .map(|place| ReviewUse {
                            place,
                            within: None,
                        });
                    calls.uses.extend(places.take(space));
                    this.next_step(question, calls, cx);
                },
            ),
            Some(Step::Functions(uri, position)) => self.ask(
                question,
                CallHierarchyPrepare::METHOD,
                move |_| place_in(TextDocumentIdentifier::new(uri), position),
                decode_list::<CallHierarchyItem>,
                cx,
                |this, question, items, cx| {
                    let items = items.into_iter().take(MAX_CALL_ITEMS);
                    calls.steps.extend(items.map(Step::Callers));
                    this.next_step(question, calls, cx);
                },
            ),
            Some(Step::Callers(item)) => self.ask(
                question,
                CallHierarchyIncomingCalls::METHOD,
                move |_| {
                    json!(CallHierarchyIncomingCallsParams {
                        item,
                        work_done_progress_params: Default::default(),
                        partial_result_params: Default::default(),
                    })
                },
                decode_list::<CallHierarchyIncomingCall>,
                cx,
                move |this, question, callers, cx| {
                    let uses = callers.iter().flat_map(
                        |CallHierarchyIncomingCall { from, from_ranges }| {
                            let within = Some(from.selection_range.start.line as usize);
                            from_ranges.iter().filter_map(move |range| {
                                let place = file_line(&from.uri, range.start)?;
                                Some(ReviewUse { place, within })
                            })
                        },
                    );
                    calls.uses.extend(uses.take(space));
                    this.next_step(question, calls, cx);
                },
            ),
        }
    }

    fn find_references(self: &Rc<Self>, question: Question, cx: &mut CommandContext<'_>) {
        let position = question.position;
        self.ask(
            question,
            References::METHOD,
            move |document| {
                json!(ReferenceParams {
                    text_document_position: TextDocumentPositionParams::new(document, position),
                    context: ReferenceContext {
                        include_declaration: false,
                    },
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                })
            },
            decode_list::<Location>,
            cx,
            |this, question, locations, cx| {
                let uses = (locations.iter())
                    .filter_map(|location| file_line(&location.uri, location.range.start))
                    .map(|place| ReviewUse {
                        place,
                        within: None,
                    })
                    .take(MAX_RESULTS)
                    .collect();
                let definition = FileLine {
                    file: question.asked.file.clone(),
                    line: question.position.line as usize,
                };
                this.show(question, definition, uses, cx);
            },
        );
    }

    /// Hands the uses to the review, if it is still in front.
    fn show(
        &self,
        question: Question,
        definition: FileLine,
        uses: Vec<ReviewUse>,
        cx: &mut CommandContext<'_>,
    ) {
        let Question {
            review,
            asked,
            name,
            ..
        } = question;
        if uses.is_empty() {
            cx.shell.set_status(format!("Nothing uses `{name}`"));
        } else if review_in_front(cx.shell).is_ok_and(|front| front.id == review) {
            let uses = ReviewUses {
                name,
                asked,
                definition,
                uses,
            };
            (cx.shell).send_to_document(review, ReviewEvent::ShowUses(uses).into());
        }
    }
}

fn report(error: &str, cx: &mut CommandContext<'_>) {
    let message = format!("{TITLE}: {error}");
    cx.shell.output().append(&message, Tone::Warning);
    cx.shell.set_status(message);
}

fn place_in(document: TextDocumentIdentifier, position: Position) -> Value {
    json!(TextDocumentPositionParams::new(document, position))
}

fn file_line(uri: &Uri, start: Position) -> Option<FileLine> {
    Some(FileLine {
        file: path_of(uri)?,
        line: start.line as usize,
    })
}

/// The innermost function around `line`, or else the innermost type, field or
/// value. `symbols` are in the order of the text.
fn symbol_at(symbols: Vec<Symbol>, line: u32) -> Option<Symbol> {
    let is_function = |symbol: &Symbol| {
        matches!(
            symbol.kind,
            SymbolKind::FUNCTION | SymbolKind::METHOD | SymbolKind::CONSTRUCTOR
        )
    };
    let only_groups = |symbol: &Symbol| {
        matches!(
            symbol.kind,
            SymbolKind::FILE
                | SymbolKind::MODULE
                | SymbolKind::NAMESPACE
                | SymbolKind::PACKAGE
                | SymbolKind::OBJECT
        )
    };
    let around =
        |symbol: &Symbol| (symbol.range.start.line..=symbol.range.end.line).contains(&line);
    let mut around: Vec<_> = symbols.into_iter().filter(around).collect();
    let at = (around.iter().rposition(is_function))
        .or_else(|| around.iter().rposition(|symbol| !only_groups(symbol)))?;
    Some(around.swap_remove(at))
}
