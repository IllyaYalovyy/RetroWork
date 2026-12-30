//! A pane that explains the code at the caret.
//!
//! While the pane is on screen it follows the caret of the active editor. Once
//! the caret rests, the language server is asked what is there, and which
//! parameter a call expects there. A pinned pane keeps what it shows until the
//! user asks about another place.

mod page;

use std::{
    cell::RefCell,
    mem,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use lsp_types::{
    Position, SymbolInformation, TextDocumentPositionParams,
    request::{HoverRequest, Request as _, SignatureHelpRequest, WorkspaceSymbolRequest},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    DesktopRequest, DocumentObserver, MarkdownModel, MenuContext, MenuId, Shell, TextLine,
    TextPoint, Tone, ViewContent, ViewEvent, ViewId, ViewLocation, ViewProvider,
};
use ropey::Rope;
use serde_json::{Value, json};

pub(crate) use self::page::GO_TO;
use self::page::{Item, Page};
pub(crate) use self::page::{document, fenced};
use crate::{
    COMMAND_DOCUMENTATION, COMMAND_PIN_DOCUMENTATION, COMMAND_SIGNATURE, LanguageServers,
    MENU_CODE, RequestError, RequestHandle, VIEW_DOCUMENTATION as VIEW, text,
    window::{CONTEXT_CODE_ORDER, navigation::served, servers::path_of, source::Source},
};

/// How long the caret rests before the server is asked about its place.
const REST: Duration = Duration::from_millis(120);
/// How long the last answer stays while the server works on the next one.
const PATIENCE: Duration = Duration::from_millis(700);
/// How far above the caret the name of a function may be that is called there.
const CALL_LINES: usize = 100;

const PURPOSE: &str = "its documentation";
const NOTHING: &str = "Nothing to explain at the caret";
const ASKING: &str = "Asking the language server…";

/// The requests that explain a place, in the order of [`Asked::answers`].
const METHODS: [&str; 2] = [HoverRequest::METHOD, SignatureHelpRequest::METHOD];

/// Registers the pane and the commands that show and pin it.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let documentation = Rc::new(Documentation {
        servers,
        state: Rc::default(),
    });
    let view = ViewId::literal(VIEW);
    cx.observe_documents(documentation.clone());
    cx.view(
        view.clone(),
        "Documentation",
        ViewLocation::Right,
        10,
        documentation.clone(),
    )?;
    cx.view_on_demand(&view)?;
    for (order, id, title, item, key, method) in [
        (
            1,
            COMMAND_SIGNATURE,
            "Signature Help",
            "signature",
            "ctrl-shift-space",
            SignatureHelpRequest::METHOD,
        ),
        (
            2,
            COMMAND_DOCUMENTATION,
            "Show Documentation",
            "documentation",
            "ctrl-alt-d",
            HoverRequest::METHOD,
        ),
    ] {
        let (shown, servers) = (documentation.clone(), Rc::clone(&documentation.servers));
        let command = CommandId::literal(id);
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                shown.show(cx.shell);
                Ok(())
            })
            // While the server starts or loads, the pane waits for it.
            .available_when(move |shell, _, _| served(&servers, shell, method))
            .in_context_when_available(),
        )?;
        cx.menu_item(
            MenuId::literal(MENU_CODE),
            item,
            title,
            command.clone(),
            None,
            order,
        )?;
        cx.context_menu_item(
            MenuContext::Editor,
            item,
            title,
            command.clone(),
            None,
            CONTEXT_CODE_ORDER + order,
        )?;
        cx.key_binding(key, command, None)?;
    }
    for (command, words) in [
        (COMMAND_SIGNATURE, &["parameters"] as &[_]),
        (COMMAND_DOCUMENTATION, &["type", "hover"] as &[_]),
    ] {
        cx.command_keywords(&CommandId::literal(command), words)?;
    }
    let pin = CommandId::literal(COMMAND_PIN_DOCUMENTATION);
    let (pinned, shown, checked) = (documentation.clone(), documentation.clone(), documentation);
    cx.register_command(
        CommandDefinition::new(pin.clone(), "Pin Documentation", move |_| {
            pinned.toggle_pin();
            Ok(())
        })
        .available_when(move |_, _, _| shown.can_pin())
        .checked_when(move |_| checked.state.borrow().pinned),
    )?;
    cx.view_action(view, "pin", pin, None, 0)
}

/// A place in a source.
#[derive(Clone, PartialEq, Eq)]
struct Place {
    source: Source,
    point: TextPoint,
}

/// What the server said about a place, or why it said nothing.
struct Answer {
    place: Place,
    page: Result<Rc<Shown>, String>,
}

/// What the pane shows for a place.
struct Shown {
    /// The module or type the item belongs to.
    owner: String,
    text: Rc<str>,
    /// Where the word that the text is about starts and ends. `None` if the
    /// text depends on the exact place of the caret.
    word: Option<(TextPoint, TextPoint)>,
}

impl Answer {
    /// Whether the server would say the same about `place`.
    fn holds_at(&self, place: &Place) -> bool {
        let word = (self.page.as_ref().ok()).and_then(|shown| shown.word);
        self.place == *place
            || (self.place.source == place.source
                && word.is_some_and(|(start, end)| start <= place.point && place.point <= end))
    }
}

/// The requests about a place that were sent.
struct Asked {
    since: Instant,
    requests: Vec<RequestHandle>,
    /// The answers that arrived, in the order of [`METHODS`].
    answers: [Option<Value>; METHODS.len()],
}

enum Step {
    /// The server is asked if the caret is still there at this time.
    Rest(Instant),
    Asked(Asked),
}

/// A place the pane is to explain next.
struct Question {
    /// Tells this question from an earlier one about the same place.
    serial: u64,
    place: Place,
    step: Step,
}

#[derive(Default)]
struct State {
    serial: u64,
    /// The user asked: the caret does not have to rest first.
    at_once: bool,
    pinned: bool,
    question: Option<Question>,
    answer: Option<Answer>,
}

struct Documentation {
    servers: Rc<LanguageServers>,
    state: Rc<RefCell<State>>,
}

impl Documentation {
    fn place(&self, shell: &Shell) -> Result<Place, String> {
        let (source, session) =
            Source::active(&self.servers, shell, HoverRequest::METHOD, PURPOSE)?;
        Ok(Place {
            source,
            point: session.cursor(),
        })
    }

    /// Shows the pane with what is at the caret now, also if it is pinned to
    /// something else.
    fn show(&self, shell: &mut Shell) {
        let place = self.place(shell).ok();
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let known = (state.answer.as_ref().zip(place.as_ref()))
            .is_some_and(|(answer, place)| answer.holds_at(place));
        if !known {
            self.withdraw(state);
            state.answer = None;
            state.at_once = true;
        }
        shell.show_view(ViewId::literal(VIEW));
    }

    fn can_pin(&self) -> Result<(), String> {
        let state = self.state.borrow();
        let shown = (state.answer.as_ref()).is_some_and(|answer| answer.page.is_ok());
        if shown || state.pinned {
            Ok(())
        } else {
            Err("There is no documentation to pin".into())
        }
    }

    fn toggle_pin(&self) {
        let mut state = self.state.borrow_mut();
        state.pinned = !state.pinned;
        self.withdraw(&mut state);
    }

    /// Cancels the question that is not answered yet.
    fn withdraw(&self, state: &mut State) {
        if let Some(Question {
            step: Step::Asked(asked),
            ..
        }) = state.question.take()
        {
            for request in &asked.requests {
                self.servers.cancel(request);
            }
        }
    }

    /// Asks the server about `place`, the caret's in the active editor.
    fn ask(&self, serial: u64, place: &Place, shell: &Shell) -> Result<Asked, RequestError> {
        let document = place.source.document;
        let position = (shell.document(document))
            .and_then(|document| document.provider.analysis_session())
            .map(|session| {
                let encoding = self.servers.encoding(document);
                text::position(&session.text(), place.point, encoding)
            })
            .ok_or(RequestError::Outdated)?;
        let mut asked = Asked {
            since: Instant::now(),
            requests: Vec::new(),
            answers: [None, None],
        };
        for (index, method) in METHODS.into_iter().enumerate() {
            let (state, servers) = (Rc::downgrade(&self.state), Rc::downgrade(&self.servers));
            let sent = self.servers.probe(
                shell,
                document,
                method,
                |text_document| {
                    json!(TextDocumentPositionParams {
                        text_document,
                        position,
                    })
                },
                move |result, cx| answered(&state, &servers, serial, index, result, cx.shell),
            );
            match sent {
                Ok(request) => asked.requests.push(request),
                Err(RequestError::Unsupported { .. }) => asked.answers[index] = Some(Value::Null),
                Err(error) => {
                    for request in &asked.requests {
                        self.servers.cancel(request);
                    }
                    return Err(error);
                }
            }
        }
        Ok(asked)
    }
}

/// Takes the answer to one of the requests of the question `serial`, and
/// answers the question once it has them all. Late answers are dropped.
fn answered(
    state: &Weak<RefCell<State>>,
    servers: &Weak<LanguageServers>,
    serial: u64,
    index: usize,
    result: Result<Value, RequestError>,
    shell: &Shell,
) {
    let (Some(state), Some(servers)) = (state.upgrade(), servers.upgrade()) else {
        return;
    };
    let mut state = state.borrow_mut();
    let Some(Question { place, step, .. }) =
        (state.question.as_mut()).filter(|question| question.serial == serial)
    else {
        return;
    };
    let Step::Asked(asked) = step else { return };
    let page = match result {
        Ok(value) => {
            asked.answers[index] = Some(value);
            let [Some(hover), Some(signature)] = &mut asked.answers else {
                return;
            };
            explain(place, hover.take(), signature.take(), &servers, shell)
        }
        // The text or the analysis changed. The place is asked about again.
        Err(RequestError::Outdated | RequestError::Loading(_)) => {
            state.question = None;
            return;
        }
        // A server that just started answers when it has read the project.
        Err(RequestError::TimedOut(_)) => {
            state.question = None;
            state.answer = None;
            return;
        }
        Err(error) => Err(error.to_string()),
    };
    let place = place.clone();
    state.question = None;
    state.answer = Some(Answer { place, page });
}

/// The name that code of the source at `path` has in a block of Markdown.
pub(crate) fn language(path: &std::path::Path) -> std::borrow::Cow<'_, str> {
    (path.extension())
        .map(|extension| extension.to_string_lossy())
        .unwrap_or_default()
}

/// What to show for the answers about `place`.
fn explain(
    place: &Place,
    hover: Value,
    signature: Value,
    servers: &LanguageServers,
    shell: &Shell,
) -> Result<Rc<Shown>, String> {
    let session = (shell.document(place.source.document))
        .and_then(|document| document.provider.analysis_session());
    let signature = match (&session, page::called(&signature)) {
        (Some(session), Some(name)) if !written(name, &session.text(), place.point) => Value::Null,
        _ => signature,
    };
    let in_call = !signature.is_null();
    let language = language(&place.source.path);
    let Some(Page { owner, text, word }) = page::page(hover, signature, &language)? else {
        return Err(NOTHING.into());
    };
    let word = word
        .filter(|_| !in_call)
        .zip(session)
        .map(|(word, session)| {
            let (text, encoding) = (session.text(), servers.encoding(place.source.document));
            let point = |position| text::point(Some(&text), position, encoding);
            (point(word.start), point(word.end))
        });
    Ok(Rc::new(Shown {
        owner,
        text: text.into(),
        word,
    }))
}

/// Whether `name` is in the lines up to `point`. A call that is not may come
/// from inside a macro, which says nothing about the code at that place.
fn written(name: &str, text: &Rope, point: TextPoint) -> bool {
    let first = point.line.saturating_sub(CALL_LINES).max(1);
    (first..=point.line).any(|line| {
        let line = text::line_content(text, line).to_string();
        line.contains(name)
    })
}

impl DocumentObserver for Documentation {
    /// Follows the caret while the pane is on screen and not pinned.
    fn documents_changed(&self, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        if state.pinned && state.answer.is_some() {
            return;
        }
        let place = shell
            .is_view_shown(VIEW)
            .then(|| self.place(shell).ok())
            .flatten();
        let Some(place) = place else {
            self.withdraw(state);
            state.answer = None;
            return;
        };
        let document = place.source.document;
        if (state.question.as_ref()).is_none_or(|question| question.place != place) {
            self.withdraw(state);
            if (state.answer.as_ref()).is_some_and(|answer| answer.holds_at(&place)) {
                return;
            }
            let rest = if mem::take(&mut state.at_once) {
                Duration::ZERO
            } else {
                REST
            };
            state.serial += 1;
            state.question = Some(Question {
                serial: state.serial,
                place,
                step: Step::Rest(Instant::now() + rest),
            });
        }
        let Some(Question {
            serial,
            place,
            step,
        }) = &mut state.question
        else {
            return;
        };
        let wake = match step {
            Step::Asked(asked) => asked.since + PATIENCE,
            Step::Rest(until) if Instant::now() < *until => *until,
            Step::Rest(_) => match self.ask(*serial, place, shell) {
                Ok(asked) => {
                    let wake = asked.since + PATIENCE;
                    *step = Step::Asked(asked);
                    wake
                }
                Err(RequestError::Busy(_) | RequestError::Outdated | RequestError::Loading(_)) => {
                    let later = Instant::now() + REST;
                    *step = Step::Rest(later);
                    later
                }
                Err(error) => {
                    let place = place.clone();
                    state.question = None;
                    state.answer = Some(Answer {
                        place,
                        page: Err(error.to_string()),
                    });
                    return;
                }
            },
        };
        if Instant::now() < wake {
            self.servers.wake_observers_at(document, wake);
        }
    }
}

impl ViewProvider for Documentation {
    fn content(&self, shell: &Shell) -> ViewContent {
        let state = self.state.borrow();
        if state.pinned
            && let Some(answer) = &state.answer
        {
            return answer.content("Pinned");
        }
        let place = match self.place(shell) {
            Ok(place) => place,
            Err(reason) => return hint(&reason),
        };
        let waited = match &state.question {
            Some(Question {
                step: Step::Asked(asked),
                ..
            }) => asked.since.elapsed(),
            _ => Duration::ZERO,
        };
        match &state.answer {
            Some(answer)
                if waited < PATIENCE
                    && answer.place.source.document == place.source.document
                    && answer.place.source.path == place.source.path =>
            {
                answer.content("")
            }
            _ => hint(ASKING),
        }
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::OpenLink(link) => self.open(&link, cx),
            _ => Ok(()),
        }
    }
}

impl Answer {
    /// The pane with this answer. `note` says why it is not about the caret.
    fn content(&self, note: &str) -> ViewContent {
        let shown = match &self.page {
            Ok(shown) => shown,
            Err(reason) => return hint(reason),
        };
        let parts: Vec<_> = [note, &shown.owner]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
        ViewContent::Markdown(MarkdownModel {
            header: (!parts.is_empty()).then(|| TextLine::new(parts.join(" · "), Tone::Muted)),
            text: shown.text.clone(),
            ..MarkdownModel::default()
        })
    }
}

fn hint(text: &str) -> ViewContent {
    ViewContent::Markdown(MarkdownModel {
        empty_hint: text.to_owned(),
        ..MarkdownModel::default()
    })
}

impl Documentation {
    /// Follows a link of the text: to a place in the editor, to the source of
    /// the item that a page of generated documentation describes, or else to
    /// the web page in the browser.
    fn open(&self, link: &str, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let unknown = || CommandError::failed(format!("This link cannot be opened: {link}"));
        let address = url::Url::parse(link).map_err(|_| unknown())?;
        match address.scheme() {
            "file" => {
                let place = address.fragment().and_then(page::linked_position);
                let mut file = address.clone();
                file.set_fragment(None);
                let path = file.to_file_path().map_err(|()| unknown())?;
                self.go_to(&path, place.unwrap_or_default(), cx.shell);
                Ok(())
            }
            "http" | "https" => {
                let sought = Item::on_page(&address)
                    .is_some_and(|item| self.find(item, address.clone(), cx.shell).is_ok());
                if !sought {
                    cx.shell.ask_desktop(DesktopRequest::Browse(address.into()));
                }
                Ok(())
            }
            _ => Err(unknown()),
        }
    }

    /// Opens the file at `path` with the caret at `position`.
    fn go_to(&self, path: &std::path::Path, position: Position, shell: &mut Shell) {
        let state = self.state.borrow();
        let encoding = (state.answer.as_ref())
            .map(|answer| self.servers.encoding(answer.place.source.document))
            .unwrap_or_default();
        retrowork_editor::open_source(shell, path, text::point(None, position, encoding));
    }

    /// Looks for the source of `item`. Opens it in the editor, or `address` in
    /// the browser if the server does not know the item.
    fn find(&self, item: Item, address: url::Url, shell: &Shell) -> Result<(), RequestError> {
        let document = (self.state.borrow().answer.as_ref())
            .map(|answer| answer.place.source.document)
            .ok_or(RequestError::NotServed)?;
        // A member is found by its own name, everything else by its path.
        let query = match &item.member {
            Some(member) => member.clone(),
            None => format!("::{}", item.path),
        };
        let encoding = self.servers.encoding(document);
        self.servers.request(
            shell,
            document,
            WorkspaceSymbolRequest::METHOD,
            |_| {
                json!({
                    "query": query,
                    "searchScope": "workspaceAndDependencies",
                    "searchKind": "allSymbols",
                })
            },
            move |result, cx| {
                let place = (result.ok())
                    .and_then(|value| serde_json::from_value(value).ok())
                    .and_then(|symbols: Vec<SymbolInformation>| found(&symbols, &item));
                match place {
                    Some((path, position)) => {
                        let point = text::point(None, position, encoding);
                        retrowork_editor::open_source(cx.shell, &path, point);
                    }
                    None => (cx.shell).ask_desktop(DesktopRequest::Browse(address.into())),
                }
            },
        )?;
        Ok(())
    }
}

/// Where `item` is declared, if one of `symbols` is certainly that item.
fn found(symbols: &[SymbolInformation], item: &Item) -> Option<(std::path::PathBuf, Position)> {
    let mut matching = symbols.iter().filter(|symbol| {
        // The type of an implementation comes with its parameters.
        let container =
            (symbol.container_name.as_deref()).map(|name| name.split('<').next().unwrap_or(name));
        symbol.name == item.name() && (item.member.is_none() || container == Some(item.owner()))
    });
    let symbol = matching.next()?;
    let location = &symbol.location;
    Some((path_of(&location.uri)?, location.range.start))
}
