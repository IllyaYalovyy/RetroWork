//! What the pane shows, and when the language server and a model are asked.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    mem::{self, discriminant},
    path::PathBuf,
    rc::{Rc, Weak},
    thread,
    time::{Duration, Instant},
};

use retrowork_assistant::{Answer, Assistant, Heard, Listener, Provider};
use retrowork_language_server::{LanguageServers, RequestError, RequestHandle};
use retrowork_platform::{
    CommandContext, CommandError, DocumentId, DocumentObserver, FocusTarget, Inbox, MarkdownModel,
    Shell, TableColumn, TableModel, TableRow, TextLine, Tone, ViewContent, ViewEvent, ViewId,
    ViewProvider, document_session::DocumentSession, markdown_text,
};
use ropey::Rope;
use serde_json::Value;

use crate::{
    VIEW_SUGGESTIONS,
    code::{Addition, Field, Kind, Struct},
    facts::{self, Missing},
    fields::{self, Suggestion, Used},
};

/// How long the caret rests before the code around it is looked at.
const REST: Duration = Duration::from_millis(150);
/// How long the user pauses before a model is asked.
const PAUSE: Duration = Duration::from_secs(1);
/// How long an answer of a model may take.
const LIMIT: Duration = Duration::from_secs(60);
/// When a language server is asked again that did not answer.
const AGAIN: Duration = Duration::from_secs(1);
/// The most structs whose answers are kept.
const MAX_ANSWERS: usize = 100;
/// The most text of a file that is looked at, in bytes.
const MAX_TEXT: usize = 1 << 20;

/// The links in the text of the pane.
const USE_CLAUDE: &str = "suggestions:use-claude";
const ASK_AGAIN: &str = "suggestions:ask-again";

/// Which text has the caret where.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Place {
    document: DocumentId,
    revision: u64,
    offset: usize,
}

/// The struct at the caret.
struct Subject {
    document: DocumentId,
    key: Key,
    code: Struct,
    used: Vec<Used>,
}

/// Tells structs apart while their fields change: the file, the name, and the
/// documentation of a definition or the place of a value.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key(PathBuf, String, String);

/// What the language server says about the value at the caret.
struct Facts {
    key: Key,
    /// The fields that the value had when the server was asked. It has to be
    /// asked again only when one of them is gone.
    had: Vec<String>,
    /// The analysis that was asked. The next one can know more.
    analysis: Option<(u64, u64)>,
    step: Step,
    /// The fields that the value lacked, as far as the server said.
    missing: Vec<Missing>,
    /// Why there is no answer yet.
    problem: Option<String>,
}

enum Step {
    /// The server is asked at this time.
    Ask(Instant),
    /// It has the question with this number.
    Asked(usize, Vec<RequestHandle>),
    Done,
}

/// A question that a model works on.
struct Asked {
    key: Key,
    kind: Kind,
    number: usize,
    since: Instant,
    /// Withdraws the question when it is dropped.
    _listener: Listener,
}

#[derive(Default)]
struct State {
    /// Where the caret is, and since when.
    place: Option<(Place, Instant)>,
    /// The place around which the code was looked at.
    seen: Option<Place>,
    subject: Option<Subject>,
    facts: Option<Facts>,
    /// The name of the selected field.
    selected: Option<String>,
    /// A model that waits for a question about this kind of code.
    ready: Option<(Kind, Listener)>,
    asked: Option<Asked>,
    answers: BTreeMap<Key, Result<Vec<Field>, String>>,
    /// Numbers the questions to the language server.
    serial: usize,
    /// How many questions a model was asked, and what the answers cost in US
    /// dollars.
    questions: usize,
    spent: f64,
    /// When a thread lets the observers run again.
    wake: Option<Instant>,
}

/// Follows the caret and knows what the code there may need.
pub(crate) struct Suggestions {
    assistant: Rc<Assistant>,
    servers: Rc<LanguageServers>,
    inbox: Inbox,
    state: RefCell<State>,
    /// For the answers of a language server, which arrive later.
    me: Weak<Self>,
}

impl Subject {
    /// The struct around `place`.
    fn find(place: Place, session: &DocumentSession) -> Option<Self> {
        let code = Struct::at(&session.text().to_string(), place.offset)?;
        let detail = match &code.kind {
            Kind::Definition { docs, .. } => docs.clone(),
            Kind::Value { open } => format!("at {open}"),
        };
        Some(Self {
            document: place.document,
            key: Key(session.path(), code.name.clone(), detail),
            used: Vec::new(),
            code,
        })
    }
}

impl Facts {
    fn about(key: Key) -> Self {
        Self {
            key,
            had: Vec::new(),
            analysis: None,
            step: Step::Ask(Instant::now()),
            missing: Vec::new(),
            problem: None,
        }
    }

    /// The server gave no answer for this reason.
    fn fail(&mut self, error: &RequestError) {
        self.problem = reason(error);
        self.step = Step::Ask(Instant::now() + AGAIN);
    }

    fn is_asked(&self, number: usize) -> bool {
        matches!(self.step, Step::Asked(asked, _) if asked == number)
    }
}

/// Why nothing is known of a value, unless the next answer will tell.
fn reason(error: &RequestError) -> Option<String> {
    Some(match error {
        RequestError::Outdated => return None,
        RequestError::NotServed => "No language server knows this file".into(),
        RequestError::Loading(name) | RequestError::Busy(name) => format!("Waiting for {name}…"),
        error => error.to_string(),
    })
}

impl State {
    /// What the server says about the struct at the caret.
    fn known(&self) -> Option<&Facts> {
        let subject = self.subject.as_ref()?;
        self.facts.as_ref().filter(|facts| facts.key == subject.key)
    }

    /// What the struct at the caret may need.
    fn listed(&self) -> Vec<Suggestion> {
        let Some(Subject {
            key, code, used, ..
        }) = &self.subject
        else {
            return Vec::new();
        };
        let proposed = match self.answers.get(key) {
            Some(Ok(proposed)) => proposed.as_slice(),
            _ => &[],
        };
        match code.kind {
            Kind::Definition { .. } => fields::needed(code, used, proposed),
            Kind::Value { .. } => {
                let missing = self.known().map_or(&[][..], |facts| &facts.missing);
                fields::lacked(code, missing, proposed)
            }
        }
    }

    fn row(&self, listed: &[Suggestion]) -> usize {
        let selected = |item: &Suggestion| Some(&item.field.name) == self.selected.as_ref();
        listed.iter().position(selected).unwrap_or(0)
    }

    fn remember(&mut self, key: Key, answer: Result<Vec<Field>, String>) {
        if self.answers.len() == MAX_ANSWERS {
            self.answers.clear();
        }
        self.answers.insert(key, answer);
    }

    /// The struct that a model has to be asked about.
    fn wanted(&self) -> Option<&Subject> {
        let subject = self.subject.as_ref()?;
        let is_open = match subject.code.kind {
            Kind::Definition { .. } => true,
            // The model gets to know what the language server says.
            Kind::Value { .. } => {
                self.known()
                    .is_some_and(|facts| matches!(facts.step, Step::Done))
                    && !self.listed().is_empty()
            }
        };
        (is_open && !self.answers.contains_key(&subject.key)).then_some(subject)
    }
}

impl Suggestions {
    pub(crate) fn new(
        assistant: Rc<Assistant>,
        servers: Rc<LanguageServers>,
        inbox: Inbox,
    ) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            assistant,
            servers,
            inbox,
            state: RefCell::default(),
            me: me.clone(),
        })
    }

    /// Passes the answers of a language server on to `then`.
    fn reply<T, F>(&self, then: F) -> impl FnOnce(T, &mut CommandContext<'_>) + use<T, F>
    where
        F: FnOnce(&Self, T, &Shell),
    {
        let me = self.me.clone();
        move |answers, cx| {
            if let Some(me) = me.upgrade() {
                then(&me, answers, cx.shell);
            }
        }
    }

    /// Lets the observers run again after `pause`.
    fn wake_in(&self, pause: Duration, state: &mut State) {
        let now = Instant::now();
        let when = now + pause;
        if state.wake.is_some_and(|wake| now < wake && wake <= when) {
            return;
        }
        state.wake = Some(when);
        let inbox = self.inbox.clone();
        // Without a thread, they run at the next event.
        let _ = thread::Builder::new()
            .name("suggestions-wake".into())
            .spawn(move || {
                thread::sleep(pause);
                let _ = inbox.post_blocking(Box::new(|_| {}));
            });
    }

    pub(crate) fn can_insert(&self, shell: &Shell) -> Result<(), String> {
        if shell.is_view_shown(VIEW_SUGGESTIONS) && self.state.borrow().listed().is_empty() {
            Err("There is nothing to insert".into())
        } else {
            Ok(())
        }
    }

    /// Puts the selected suggestion into the text, or shows the pane if it is
    /// hidden.
    pub(crate) fn insert_selected(&self, shell: &mut Shell) -> Result<(), CommandError> {
        if !shell.is_view_shown(VIEW_SUGGESTIONS) {
            shell.show_view(ViewId::literal(VIEW_SUGGESTIONS));
            return Ok(());
        }
        let row = {
            let state = self.state.borrow();
            state.row(&state.listed())
        };
        self.insert(row, shell).map_err(CommandError::failed)
    }

    /// Adds the field in `row` to the struct. The one after it is selected
    /// then.
    fn insert(&self, row: usize, shell: &Shell) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        let listed = state.listed();
        let field = &listed.get(row).ok_or("There is nothing to insert")?.field;
        let subject = state
            .subject
            .as_ref()
            .ok_or("The caret is not in a struct")?;
        let session = session(shell, subject.document).ok_or("The file is closed")?;
        // The struct may have changed since the caret rested.
        let text = session.text().to_string();
        let code = (session.selection())
            .and_then(|range| Struct::at(&text, range.end))
            .filter(|code| {
                code.name == subject.code.name
                    && discriminant(&code.kind) == discriminant(&subject.code.kind)
            })
            .ok_or("The caret has left the struct")?;
        if code.has(&field.name) {
            return Err("The struct has this field".into());
        }
        let Addition {
            range,
            text: added,
            selected,
        } = code.add(field);
        let selected = range.start + selected.start..range.start + selected.end;
        let text = [&text[..range.start], &added, &text[range.end..]].concat();
        session.replace_selecting(session.revision(), Rope::from_str(&text), selected)?;
        state.selected = listed.get(row + 1).map(|next| next.field.name.clone());
        Ok(())
    }

    /// Cancels what the language server still works on for `facts`. It is asked
    /// again if they are kept.
    fn withdraw(&self, facts: &mut Facts) {
        let before = mem::replace(&mut facts.step, Step::Ask(Instant::now()));
        if let Step::Asked(_, requests) = before {
            requests
                .iter()
                .for_each(|request| self.servers.cancel(request));
        }
    }

    /// Asks the language server which fields the value at the caret lacks,
    /// unless it said so already.
    fn look_up(&self, shell: &Shell, state: &mut State) {
        let State {
            subject,
            facts: known,
            serial,
            ..
        } = state;
        let value = subject
            .as_ref()
            .and_then(|subject| match subject.code.kind {
                Kind::Value { open } => Some((subject, open)),
                Kind::Definition { .. } => None,
            });
        // What is known of another value is of no use.
        let is_other = |facts: &mut Facts| value.is_none_or(|(value, _)| value.key != facts.key);
        if let Some(mut other) = known.take_if(is_other) {
            self.withdraw(&mut other);
        }
        let Some((subject, open)) = value else {
            return;
        };
        let facts = known.get_or_insert_with(|| Facts::about(subject.key.clone()));
        let analysis = self.servers.analysis_epoch(subject.document, facts::METHOD);
        if facts.analysis != analysis.as_ref().ok().copied()
            || facts.had.iter().any(|name| !subject.code.has(name))
        {
            self.withdraw(facts);
            facts.analysis = analysis.as_ref().ok().copied();
            facts.had.clone_from(&subject.code.fields);
        }
        if let Err(error) = analysis {
            // The observers run again when that changes.
            facts.problem = reason(&error);
            return;
        }
        let Step::Ask(when) = facts.step else { return };
        let left = when.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            return self.wake_in(left, state);
        }
        let Some(session) = session(shell, subject.document) else {
            return;
        };
        *serial += 1;
        let number = *serial;
        let code = (&session.text(), open);
        let reply = self.reply(move |me, answers, shell| me.found(number, answers, shell));
        match facts::ask(&self.servers, shell, subject.document, code, reply) {
            Ok(requests) => facts.step = Step::Asked(number, requests),
            Err(error) => {
                facts.fail(&error);
                self.wake_in(AGAIN, state);
            }
        }
    }

    /// Takes the fields that the value at the caret lacks, and asks for their
    /// documentation.
    fn found(&self, number: usize, answers: Result<Vec<Value>, RequestError>, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let State { subject, facts, .. } = &mut *state;
        let Some(facts) = facts.as_mut().filter(|facts| facts.is_asked(number)) else {
            return;
        };
        let answers = match answers {
            Ok(answers) => answers,
            Err(error) => return facts.fail(&error),
        };
        let Some((document, open)) = subject
            .as_ref()
            .and_then(|subject| match subject.code.kind {
                Kind::Value { open } => Some((subject.document, open)),
                Kind::Definition { .. } => None,
            })
        else {
            return;
        };
        let Some(session) = session(shell, document) else {
            return;
        };
        let (text, encoding) = (session.text(), self.servers.encoding(document));
        let offset = |position| encoding.offset(&text, position);
        facts.missing = facts::missing(answers, (&text.to_string(), open), offset);
        facts.problem = None;
        facts.step = Step::Done;
        if facts.missing.is_empty() {
            return;
        }
        let reply = self.reply(move |me, answers, _| me.described(number, answers));
        let sent = facts::describe(&self.servers, shell, document, &facts.missing, reply);
        match sent {
            Ok(requests) => facts.step = Step::Asked(number, requests),
            Err(error) => facts.fail(&error),
        }
    }

    /// Takes the documentation of the fields that the value at the caret lacks.
    fn described(&self, number: usize, answers: Result<Vec<Value>, RequestError>) {
        let mut state = self.state.borrow_mut();
        let Some(facts) = state.facts.as_mut().filter(|facts| facts.is_asked(number)) else {
            return;
        };
        match answers {
            Ok(answers) => {
                for (missing, answer) in facts.missing.iter_mut().zip(answers) {
                    missing.field.docs = facts::docs(answer);
                }
                facts.step = Step::Done;
            }
            Err(error) => facts.fail(&error),
        }
    }

    /// Takes the answer to a question, unless the question was withdrawn.
    fn answered(&self, number: usize, answer: Result<Answer, String>) {
        let mut state = self.state.borrow_mut();
        if let Some(asked) = state.asked.take_if(|asked| asked.number == number) {
            let price = answer.as_ref().ok().and_then(|answer| answer.price);
            state.spent += price.unwrap_or_default();
            let fields = answer.and_then(|answer| fields::proposed(&asked.kind, answer));
            state.remember(asked.key, fields);
        }
    }

    /// Asks a model about the struct at the caret if there is no answer yet,
    /// once the user pauses. The model gets ready before.
    fn ask(&self, rested: Duration, state: &mut State) {
        if self.assistant.name().is_none() {
            (state.ready, state.asked) = (None, None);
            return;
        }
        if let Some(asked) = &state.asked
            && state
                .wanted()
                .is_none_or(|subject| subject.key == asked.key)
        {
            // An answer is worth its wait even if the caret has left.
            let left = LIMIT.saturating_sub(asked.since.elapsed());
            if !left.is_zero() {
                return self.wake_in(left, state);
            }
            if let Some(Asked { key, .. }) = state.asked.take() {
                state.remember(key, Err("There was no answer in a minute".into()));
            }
            return;
        }
        state.asked = None;
        let ready = state.ready.take();
        let Some(Subject {
            key, code, used, ..
        }) = state.wanted()
        else {
            return;
        };
        let (key, kind) = (key.clone(), code.kind.clone());
        let ready = ready.filter(|(other, _)| discriminant(other) == discriminant(&kind));
        let mut listener = match ready {
            Some((_, listener)) => listener,
            None => match (self.assistant).listen(&fields::topic(&kind), self.inbox.clone()) {
                Ok(listener) => listener,
                Err(problem) => return state.remember(key, Err(problem)),
            },
        };
        if rested < PAUSE {
            state.ready = Some((kind, listener));
            return self.wake_in(PAUSE - rested, state);
        }
        let number = state.questions + 1;
        let missing = state.known().map_or(&[][..], |facts| &facts.missing);
        let question = fields::question(code, used, missing);
        let asked = listener.ask(&question, move |heard, cx| {
            if let Heard::Answer(answer) = heard
                && let Some(suggestions) = cx.services.get::<Suggestions>()
            {
                suggestions.answered(number, answer);
            }
        });
        if let Err(problem) = asked {
            return state.remember(key, Err(problem));
        }
        state.questions = number;
        state.asked = Some(Asked {
            key,
            kind,
            number,
            since: Instant::now(),
            _listener: listener,
        });
        self.wake_in(LIMIT, state);
    }
}

fn session(shell: &Shell, document: DocumentId) -> Option<DocumentSession> {
    shell.document(document)?.provider.session()
}

/// The Rust file that the user edits, if any.
fn edited(shell: &Shell) -> Option<(DocumentId, DocumentSession)> {
    let document = shell.active_document()?;
    let session = document.provider.session()?;
    let is_rust = (session.path().extension()).is_some_and(|extension| extension == "rs");
    let is_small = session.text().len() <= MAX_TEXT;
    (is_rust && is_small && !session.is_read_only()).then_some((document.id, session))
}

impl DocumentObserver for Suggestions {
    fn documents_changed(&self, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let edited = (shell.is_view_shown(VIEW_SUGGESTIONS)).then(|| edited(shell));
        let Some((document, session)) = edited.flatten() else {
            if let Some(facts) = &mut state.facts {
                self.withdraw(facts);
            }
            // What a model was asked is paid for.
            *state = State {
                asked: state.asked.take(),
                answers: mem::take(&mut state.answers),
                serial: state.serial,
                questions: state.questions,
                spent: state.spent,
                ..State::default()
            };
            return;
        };
        let Some(selection) = session.selection() else {
            // The editor takes in a new text and then tells where the caret is.
            state.place = None;
            return;
        };
        let place = Place {
            document,
            revision: session.revision(),
            offset: selection.end,
        };
        let since = (state.place)
            .filter(|(known, _)| *known == place)
            .map_or_else(Instant::now, |(_, since)| since);
        state.place = Some((place, since));
        let rested = since.elapsed();
        if state.seen != Some(place) {
            if rested < REST {
                return self.wake_in(REST - rested, state);
            }
            state.seen = Some(place);
            state.subject = Subject::find(place, &session);
        }
        if let Some(Subject { code, used, .. }) = &mut state.subject
            && matches!(code.kind, Kind::Definition { .. })
        {
            *used = fields::used(shell, &code.name);
        }
        self.look_up(shell, state);
        self.ask(rested, state);
    }
}

/// Shows the suggestions and carries out what the user asks for there.
pub(crate) struct Pane(pub(crate) Rc<Suggestions>);

impl State {
    /// One line about what is listed for the struct `about`.
    fn summary(&self, subject: &Subject, assistant: Option<&str>, is_empty: bool) -> String {
        let name = &subject.code.name;
        let subject_line = match subject.code.kind {
            Kind::Definition { .. } => format!("Fields for {name}"),
            Kind::Value { .. } => match self.known() {
                Some(Facts {
                    step: Step::Done, ..
                }) if is_empty => {
                    return format!("Nothing is missing in {name}");
                }
                Some(Facts {
                    problem: Some(problem),
                    ..
                }) if is_empty => return problem.clone(),
                _ if is_empty => return format!("Looking for the fields of {name}…"),
                _ => format!("Missing in {name}"),
            },
        };
        match (assistant, self.answers.get(&subject.key)) {
            (None, _) => subject_line,
            (Some(assistant), Some(Ok(_))) => format!("{subject_line}, by {assistant}"),
            (Some(assistant), Some(Err(_))) => format!("{subject_line}, without {assistant}"),
            (Some(assistant), None) => format!("{subject_line}, asking {assistant}…"),
        }
    }

    /// What to say about the model that was asked, as Markdown.
    fn about_model(&self, subject: &Subject, has_assistant: bool) -> String {
        let again = || {
            let questions = match self.questions {
                1 => "1 question".to_owned(),
                many => format!("{many} questions"),
            };
            format!(
                "[Ask again]({ASK_AGAIN}) · {questions} so far, worth ${:.3}",
                self.spent
            )
        };
        match (has_assistant, self.answers.get(&subject.key)) {
            (true, Some(Err(problem))) => format!("\n{}\n\n{}\n", markdown_text(problem), again()),
            (true, Some(Ok(_))) => format!("\n{}\n", again()),
            (false, _) if matches!(subject.code.kind, Kind::Definition { .. }) => format!(
                "\nClaude can propose fields, and values for them, from the code around. When \
                 you pause in a struct while this pane is open, the program `claude` sends that \
                 code to Anthropic.\n\n[Use Claude]({USE_CLAUDE})\n"
            ),
            _ => String::new(),
        }
    }
}

impl ViewProvider for Pane {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let Some(subject) = &state.subject else {
            return ViewContent::Markdown(MarkdownModel {
                empty_hint: "Put the caret between the braces of a struct, where it is defined \
                             or made, to see which fields it may need."
                    .into(),
                ..MarkdownModel::default()
            });
        };
        let listed = state.listed();
        let row = state.row(&listed);
        let assistant = self.0.assistant.signature(fields::MODEL);
        let summary = state.summary(subject, assistant.as_deref(), listed.is_empty());
        let chosen = listed.get(row).map(|chosen| chosen.text(&subject.code));
        let about = state.about_model(subject, assistant.is_some());
        let text = MarkdownModel {
            text: (chosen.unwrap_or_default() + &about).into(),
            ..MarkdownModel::default()
        };
        if listed.is_empty() {
            return ViewContent::Markdown(MarkdownModel {
                header: Some(TextLine::new(summary, Tone::Muted)),
                ..text
            });
        }
        let rows = (listed.iter())
            .map(|Suggestion { field, .. }| TableRow {
                cells: vec![field.declaration()],
                tone: Tone::Normal,
                kind: None,
            })
            .collect();
        let table = TableModel {
            columns: vec![TableColumn::new(&summary, None)],
            rows: Rc::new(rows),
            selected: Some(row),
            filter: None,
            summary: String::new(),
        };
        ViewContent::TableText(table, text)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let suggestions = &self.0;
        match event {
            ViewEvent::RowSelect(row) => {
                let mut state = suggestions.state.borrow_mut();
                state.selected = (state.listed().get(row)).map(|chosen| chosen.field.name.clone());
            }
            ViewEvent::RowActivate(row) => {
                suggestions
                    .insert(row, cx.shell)
                    .map_err(CommandError::failed)?;
                cx.shell.request_focus(FocusTarget::DocumentEditor);
            }
            ViewEvent::OpenLink(link) if link == USE_CLAUDE => {
                (suggestions.assistant.choose(Provider::Claude, cx.shell))
                    .map_err(CommandError::failed)?;
            }
            ViewEvent::OpenLink(link) if link == ASK_AGAIN => {
                let mut state = suggestions.state.borrow_mut();
                if let Some(key) = state.subject.as_ref().map(|subject| subject.key.clone()) {
                    state.answers.remove(&key);
                }
            }
            _ => {}
        }
        Ok(())
    }
}
