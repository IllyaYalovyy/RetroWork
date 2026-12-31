//! What the code at the caret may need, and when the language server and a
//! model are asked about it.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    mem::{self, discriminant},
    path::PathBuf,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use retrowork_assistant::{Answer, Assistant, Listener};
use retrowork_language_server::{LanguageServers, RequestError, RequestHandle};
use retrowork_platform::{
    Alarm, CommandContext, DocumentId, DocumentObserver, Shell, document_session::DocumentSession,
    host::Host,
};
use retrowork_projects::ProjectWorkspace;
use ropey::Rope;
use serde_json::Value;

use crate::{
    VIEW_SUGGESTIONS,
    window::{
        caret::{Caret, Place},
        code::{Addition, Code, Kind, Part, lines_around},
        edited,
        facts::{self, Missing},
        fields::{self, Suggestion, Used},
    },
};

/// How long the caret rests before the code around it is looked at.
const REST: Duration = Duration::from_millis(150);
/// How long the user pauses before a model is asked.
const PAUSE: Duration = Duration::from_secs(1);
/// How long an answer of a model may take. One on the user's machine can be slow.
pub(crate) const LIMIT: Duration = Duration::from_secs(180);
/// What is said when it takes longer.
pub(crate) const LATE: &str = "There was no answer in three minutes";
/// When a language server is asked again that did not answer.
const AGAIN: Duration = Duration::from_secs(1);
/// The most structs whose answers are kept.
const MAX_ANSWERS: usize = 100;

/// Code around the caret that can lack something.
struct Subject {
    key: Key,
    code: Code,
    /// The fields that code uses although the struct has none of the name.
    used: Vec<Used>,
    facts: Facts,
}

/// Tells code apart while its parts change: the file, the name, and the
/// documentation of a definition or the place of anything else.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key(PathBuf, String, String);

/// What the language server says about code. It knows nothing about the
/// definition of a struct.
struct Facts {
    /// The parts that the code had when the server was asked.
    had: Vec<String>,
    /// The analysis that was asked. The next one can know more.
    analysis: Option<(u64, u64)>,
    step: Step,
    /// What the code lacked, as far as the server said.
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
    listener: Listener,
}

#[derive(Default)]
struct State {
    caret: Caret,
    /// The place around which the code was looked at.
    seen: Option<Place>,
    /// What is around it, the innermost first.
    subjects: Vec<Subject>,
    /// The name of the selected part.
    selected: Option<String>,
    /// A model that waits for a question about this kind of code.
    ready: Option<(Kind, Listener)>,
    asked: Option<Asked>,
    answers: BTreeMap<Key, Result<Vec<Part>, String>>,
    /// Numbers the questions to the language server and to a model.
    serial: usize,
}

/// How far the answer of a model about a struct is.
pub(crate) enum Proposals {
    /// The model is asked, or will be.
    Expected,
    /// Whether it proposed anything.
    Known(bool),
    Failed(String),
}

/// What the pane shows of the code at the caret.
pub(crate) struct Shown {
    pub(crate) code: Code,
    /// What it may need, and which of that is selected.
    pub(crate) listed: Vec<Suggestion>,
    pub(crate) selected: usize,
    /// Whether the language server has told what the code lacks, or why it has
    /// not yet.
    pub(crate) is_known: Result<bool, String>,
    /// What a model says about it. `None` if none is asked about such code.
    pub(crate) proposals: Option<Proposals>,
}

/// Follows the caret and knows what the code there may need.
pub(crate) struct Needs {
    assistant: Rc<Assistant>,
    workspace: Rc<ProjectWorkspace>,
    servers: Rc<LanguageServers>,
    /// Where the files of the projects are.
    host: Host,
    alarm: Alarm,
    state: RefCell<State>,
    /// For the answers of a language server, which arrive later.
    me: Weak<Self>,
}

impl Subject {
    /// The code around `place`.
    fn around(place: Place, session: &DocumentSession) -> Vec<Self> {
        let subject = |code: Code| {
            let detail = match &code.kind {
                Kind::Definition { docs, .. } => docs.clone(),
                Kind::Value { open: at }
                | Kind::Match { start: at, .. }
                | Kind::Impl { start: at, .. } => format!("at {at}"),
            };
            Self {
                key: Key(session.path(), code.name.clone(), detail),
                code,
                used: Vec::new(),
                facts: Facts::default(),
            }
        };
        let around = Code::around(&session.text().to_string(), place.offset);
        around.into_iter().map(subject).collect()
    }

    fn is_definition(&self) -> bool {
        matches!(self.code.kind, Kind::Definition { .. })
    }

    /// Whether a model can be asked about it.
    fn is_struct(&self) -> bool {
        matches!(self.code.kind, Kind::Definition { .. } | Kind::Value { .. })
    }
}

impl Default for Facts {
    fn default() -> Self {
        Self {
            had: Vec::new(),
            analysis: None,
            step: Step::Ask(Instant::now()),
            missing: Vec::new(),
            problem: None,
        }
    }
}

impl Facts {
    /// The server gave no answer for this reason.
    fn fail(&mut self, error: &RequestError) {
        self.problem = reason(error);
        self.step = Step::Ask(Instant::now() + AGAIN);
    }

    fn is_asked(&self, number: usize) -> bool {
        matches!(self.step, Step::Asked(asked, _) if asked == number)
    }

    fn is_known(&self) -> bool {
        matches!(self.step, Step::Done)
    }

    /// Whether they are not true of `code` as it is now.
    fn are_old(&self, code: &Code) -> bool {
        match code.kind {
            // A field that was added is left out of the list.
            Kind::Value { .. } => self.had.iter().any(|name| !code.has(name)),
            // Another arm can stand for several that were missing.
            _ => self.had != code.parts,
        }
    }
}

/// Why nothing is known of some code, unless the next answer will tell.
fn reason(error: &RequestError) -> Option<String> {
    Some(match error {
        RequestError::Outdated => return None,
        RequestError::NotServed => "No language server knows this file".into(),
        RequestError::Loading(name) | RequestError::Busy(name) => format!("Waiting for {name}…"),
        error => error.to_string(),
    })
}

impl State {
    /// What `subject` may need.
    fn listed(&self, subject: &Subject) -> Vec<Suggestion> {
        let proposed = match self.answers.get(&subject.key) {
            Some(Ok(proposed)) => proposed.as_slice(),
            _ => &[],
        };
        if subject.is_definition() {
            fields::needed(&subject.code, &subject.used, proposed)
        } else {
            fields::lacked(&subject.code, &subject.facts.missing, proposed)
        }
    }

    /// The code to show, with what it may need: the innermost that lacks
    /// something, or a struct of which that is not known yet. Otherwise it is the
    /// innermost, so that the pane can say why nothing is listed.
    fn shown(&self) -> Option<(&Subject, Vec<Suggestion>)> {
        let with_needs = |subject| (subject, self.listed(subject));
        let is_shown = |(subject, listed): &(&Subject, Vec<Suggestion>)| {
            let is_open = subject.is_struct() && !subject.facts.is_known();
            !listed.is_empty() || is_open
        };
        (self.subjects.iter().map(with_needs).find(is_shown))
            .or_else(|| self.subjects.first().map(with_needs))
    }

    fn row(&self, listed: &[Suggestion]) -> usize {
        let selected = |item: &Suggestion| Some(&item.part.name) == self.selected.as_ref();
        listed.iter().position(selected).unwrap_or(0)
    }

    fn remember(&mut self, key: Key, answer: Result<Vec<Part>, String>) {
        if self.answers.len() == MAX_ANSWERS {
            self.answers.clear();
        }
        self.answers.insert(key, answer);
    }

    /// The struct that a model has to be asked about.
    fn wanted(&self) -> Option<&Subject> {
        let subject = self.subjects.first().filter(|first| first.is_struct())?;
        // The model gets to know what the language server says.
        let is_open =
            subject.is_definition() || subject.facts.is_known() && !self.listed(subject).is_empty();
        (is_open && !self.answers.contains_key(&subject.key)).then_some(subject)
    }

    /// The code about which the language server has the question `number`.
    fn asked_about(&mut self, number: usize) -> Option<&mut Subject> {
        (self.subjects.iter_mut()).find(|subject| subject.facts.is_asked(number))
    }
}

impl Needs {
    pub(crate) fn new(
        assistant: Rc<Assistant>,
        workspace: Rc<ProjectWorkspace>,
        servers: Rc<LanguageServers>,
        host: Host,
    ) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            assistant,
            workspace,
            servers,
            alarm: crate::window::alarm(&host),
            host,
            state: RefCell::default(),
            me: me.clone(),
        })
    }

    /// What the pane shows, if the caret is in code that can lack something.
    pub(crate) fn shown(&self) -> Option<Shown> {
        let state = self.state.borrow();
        let (subject, listed) = state.shown()?;
        let facts = &subject.facts;
        Some(Shown {
            code: subject.code.clone(),
            selected: state.row(&listed),
            listed,
            is_known: match &facts.problem {
                Some(problem) if !facts.is_known() => Err(problem.clone()),
                _ => Ok(facts.is_known()),
            },
            proposals: subject
                .is_struct()
                .then(|| match state.answers.get(&subject.key) {
                    None => Proposals::Expected,
                    Some(Ok(proposed)) => Proposals::Known(!proposed.is_empty()),
                    Some(Err(problem)) => Proposals::Failed(problem.clone()),
                }),
        })
    }

    /// Who makes the proposals, if somebody does.
    pub(crate) fn signature(&self) -> Option<String> {
        self.assistant.signature(fields::MODEL)
    }

    pub(crate) fn is_empty(&self) -> bool {
        let state = self.state.borrow();
        state.shown().is_none_or(|(_, listed)| listed.is_empty())
    }

    pub(crate) fn select(&self, row: usize) {
        let mut state = self.state.borrow_mut();
        let chosen = state.shown().and_then(|(_, listed)| {
            let chosen = listed.into_iter().nth(row)?;
            Some(chosen.part.name)
        });
        state.selected = chosen;
    }

    /// Has the model propose something else for the struct at the caret.
    pub(crate) fn ask_again(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(key) = state.subjects.first().map(|subject| subject.key.clone()) {
            state.answers.remove(&key);
        }
    }

    /// Adds the selected part to the code at the caret.
    pub(crate) fn insert_selected(&self, shell: &Shell) -> Result<(), String> {
        let row = {
            let state = self.state.borrow();
            state.shown().map_or(0, |(_, listed)| state.row(&listed))
        };
        self.insert(row, shell)
    }

    /// Adds the part in `row` to the code at the caret. The one after it is
    /// selected then.
    pub(crate) fn insert(&self, row: usize, shell: &Shell) -> Result<(), String> {
        const NOTHING: &str = "There is nothing to insert";
        let mut state = self.state.borrow_mut();
        let (subject, listed) = state.shown().ok_or(NOTHING)?;
        let part = &listed.get(row).ok_or(NOTHING)?.part;
        let place = state.seen.ok_or(NOTHING)?;
        let session = session(shell, place.document).ok_or("The file is closed")?;
        // The code may have changed since the caret rested.
        let text = session.text().to_string();
        let caret = session.selection().map(|range| range.end);
        let around = caret.map_or_else(Vec::new, |caret| Code::around(&text, caret));
        let is_same = |code: &&Code| {
            code.name == subject.code.name
                && discriminant(&code.kind) == discriminant(&subject.code.kind)
        };
        let code = (around.iter().find(is_same))
            .ok_or_else(|| format!("The caret has left {}", subject.code.name))?;
        if code.has(&part.name) {
            return Err(format!("{} is there already", part.name));
        }
        let Addition {
            range,
            text: added,
            selected,
        } = code.add(part);
        let selected = range.start + selected.start..range.start + selected.end;
        let text = [&text[..range.start], &added, &text[range.end..]].concat();
        session.replace_selecting(session.revision(), Rope::from_str(&text), selected)?;
        let next = listed.get(row + 1).map(|next| next.part.name.clone());
        state.selected = next;
        Ok(())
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

    /// Looks at the code around `place`. What the language server said about
    /// code that is still there is kept.
    fn look_at(&self, place: Place, session: &DocumentSession, state: &mut State) {
        state.seen = Some(place);
        let around = Subject::around(place, session);
        let mut before = mem::replace(&mut state.subjects, around);
        for subject in &mut state.subjects {
            if let Some(same) = before.iter().position(|known| known.key == subject.key) {
                subject.facts = before.swap_remove(same).facts;
            }
        }
        for mut gone in before {
            self.withdraw(&mut gone.facts);
        }
    }

    /// Asks the language server what `subject` lacks, unless it said so
    /// already. `serial` numbers the question.
    fn look_up(&self, place: Place, subject: &mut Subject, serial: &mut usize, shell: &Shell) {
        let Subject { code, facts, .. } = subject;
        let analysis = self.servers.analysis_epoch(place.document, facts::METHOD);
        if facts.analysis != analysis.as_ref().ok().copied() || facts.are_old(code) {
            self.withdraw(facts);
            facts.analysis = analysis.as_ref().ok().copied();
            facts.had.clone_from(&code.parts);
        }
        if let Err(error) = analysis {
            // The observers run again when that changes.
            facts.problem = reason(&error);
            return;
        }
        let Step::Ask(when) = facts.step else { return };
        let left = when.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            return self.alarm.set(left);
        }
        let Some(session) = session(shell, place.document) else {
            return;
        };
        *serial += 1;
        let number = *serial;
        // The code can have changed since a question that had no answer.
        facts.had.clone_from(&code.parts);
        let code = (&session.text(), &code.kind);
        let reply = self.reply(move |me, answers, shell| me.listed(number, answers, shell));
        match facts::ask(&self.servers, shell, place.document, code, reply) {
            Ok(requests) => facts.step = Step::Asked(number, requests),
            Err(error) => {
                facts.fail(&error);
                self.alarm.set(AGAIN);
            }
        }
    }

    /// Has the language server complete what it said about code at the caret.
    fn listed(&self, number: usize, answers: Result<Vec<Value>, RequestError>, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let document = state.seen.map(|place| place.document);
        let (Some(Subject { code, facts, .. }), Some(document)) =
            (state.asked_about(number), document)
        else {
            return;
        };
        if let Ok(known) = &answers {
            let reply = self.reply(move |me, answers, shell| me.found(number, answers, shell));
            let known = (known.as_slice(), &code.kind);
            match facts::complete(&self.servers, shell, document, known, reply) {
                Ok(requests) if requests.is_empty() => {}
                Ok(requests) => {
                    facts.step = Step::Asked(number, requests);
                    return;
                }
                Err(error) => return facts.fail(&error),
            }
        }
        drop(state);
        self.found(number, answers, shell);
    }

    /// Takes what code at the caret lacks, and asks for the documentation of
    /// that.
    fn found(&self, number: usize, answers: Result<Vec<Value>, RequestError>, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let document = state.seen.map(|place| place.document);
        let (Some(Subject { code, facts, .. }), Some(document)) =
            (state.asked_about(number), document)
        else {
            return;
        };
        let answers = match answers {
            Ok(answers) => answers,
            Err(error) => return facts.fail(&error),
        };
        let Some(session) = session(shell, document) else {
            return;
        };
        let (text, encoding) = (session.text(), self.servers.encoding(document));
        let offset = |position| encoding.offset(&text, position);
        let docs: BTreeMap<_, _> = (facts.missing.drain(..))
            .map(|missing| (missing.part.name, missing.part.docs))
            .collect();
        facts.missing = facts::missing(answers, (&text.to_string(), code), offset);
        // Until it is there again, the documentation is as it was.
        for missing in &mut facts.missing {
            if let Some(docs) = docs.get(&missing.part.name) {
                missing.part.docs.clone_from(docs);
            }
        }
        facts.problem = None;
        facts.step = Step::Done;
        if !facts::is_described(&facts.missing) {
            return;
        }
        let reply = self.reply(move |me, answers, _| me.described(number, answers));
        let sent = facts::describe(&self.servers, shell, document, &facts.missing, reply);
        match sent {
            Ok(requests) => facts.step = Step::Asked(number, requests),
            Err(error) => facts.fail(&error),
        }
    }

    /// Takes the documentation of what code at the caret lacks.
    fn described(&self, number: usize, answers: Result<Vec<Value>, RequestError>) {
        let mut state = self.state.borrow_mut();
        let Some(Subject { facts, .. }) = state.asked_about(number) else {
            return;
        };
        match answers {
            Ok(answers) => {
                facts::document(&mut facts.missing, answers);
                facts.step = Step::Done;
            }
            Err(error) => facts.fail(&error),
        }
    }

    /// Takes the answer to a question, unless the question was withdrawn.
    fn answered(&self, number: usize, answer: Result<Answer, String>) {
        let mut state = self.state.borrow_mut();
        if let Some(asked) = state.asked.take_if(|asked| asked.number == number) {
            let fields = answer.and_then(|answer| fields::proposed(&asked.kind, answer));
            state.remember(asked.key, fields);
        }
    }

    /// Asks a model about the struct at the caret if there is no answer yet,
    /// once the user pauses. The model gets ready before.
    fn ask(&self, rested: Duration, session: &DocumentSession, state: &mut State) {
        let may_see = || crate::window::may_see(&self.assistant, &self.workspace, &session.path());
        if self.assistant.name(fields::MODEL).is_none() || may_see().is_err() {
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
                return self.alarm.set(left);
            }
            if let Some(Asked { key, listener, .. }) = state.asked.take() {
                listener.give_up(LATE);
                state.remember(key, Err(LATE.into()));
            }
            return;
        }
        state.asked = None;
        let ready = state.ready.take();
        let Some(Subject {
            key,
            code,
            used,
            facts,
        }) = state.wanted()
        else {
            return;
        };
        let (key, kind) = (key.clone(), code.kind.clone());
        let ready = ready.filter(|(other, _)| discriminant(other) == discriminant(&kind));
        let mut listener = match ready {
            Some((_, listener)) => listener,
            None => match (self.assistant).listen(&fields::topic(&kind), &self.host) {
                Ok(listener) => listener,
                Err(problem) => return state.remember(key, Err(problem)),
            },
        };
        if rested < PAUSE {
            state.ready = Some((kind, listener));
            return self.alarm.set(PAUSE - rested);
        }
        let number = state.serial + 1;
        let lines = lines_around(&session.text().to_string(), code.range.clone());
        let question = fields::question(code, &lines, used, &facts.missing);
        let asked = listener.ask(&question, move |heard, cx| {
            if let Some(answer) = heard.end()
                && let Some(needs) = cx.services.get::<Needs>()
            {
                needs.answered(number, answer);
            }
        });
        if let Err(problem) = asked {
            return state.remember(key, Err(problem));
        }
        state.serial = number;
        state.asked = Some(Asked {
            key,
            kind,
            number,
            since: Instant::now(),
            listener,
        });
        self.alarm.set(LIMIT);
    }
}

fn session(shell: &Shell, document: DocumentId) -> Option<DocumentSession> {
    shell.document(document)?.provider.session()
}

impl DocumentObserver for Needs {
    fn documents_changed(&self, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let edited = (shell.is_view_shown(VIEW_SUGGESTIONS)).then(|| edited(shell));
        let Some((document, session)) = edited.flatten() else {
            for mut subject in state.subjects.drain(..) {
                self.withdraw(&mut subject.facts);
            }
            // What a model was asked is paid for.
            *state = State {
                asked: state.asked.take(),
                answers: mem::take(&mut state.answers),
                serial: state.serial,
                ..State::default()
            };
            return;
        };
        let Some((place, rested)) = state.caret.follow(document, &session) else {
            return;
        };
        if state.seen != Some(place) {
            if rested < REST {
                return self.alarm.set(REST - rested);
            }
            self.look_at(place, &session, state);
        }
        for subject in &mut state.subjects {
            if subject.is_definition() {
                subject.used = fields::used(shell, &subject.code.name);
            } else {
                self.look_up(place, subject, &mut state.serial, shell);
            }
        }
        self.ask(rested, &session, state);
    }
}
