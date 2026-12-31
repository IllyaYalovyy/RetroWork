//! Whether a function that the user begins to write is there already.
//!
//! While the caret is in a new function, the functions of the project that are
//! like it are looked for, beside its files. If the user chose a model, it
//! tells which of them does the same, or which one of the standard library.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use ra_ap_syntax::{
    AstNode, Edition, SourceFile,
    ast::{self, HasAttrs},
};
use retrowork_assistant::{Answer, Assistant, Listener, Model, Topic};
use retrowork_editor::open_source;
use retrowork_host::work;
use retrowork_platform::{
    Alarm, CommandContext, DocumentId, DocumentObserver, Shell, TextPoint, Tone,
    document_file::moved_path,
    host::{Host, Running},
    unsaved::{ToldTexts, unsaved_texts},
};
use retrowork_projects::ProjectWorkspace;
use serde::Deserialize;
use serde_json::json;

use crate::{
    VIEW_SUGGESTIONS,
    functions::{Key, each},
    known::{Alike, FindAlike, Head, Known, Search, is_of_trait},
    window::functions::{self, functions},
    window::{
        caret::{Caret, Place},
        edited,
        needs::{LATE, LIMIT},
    },
};

/// How long the caret rests before the text is looked at.
const REST: Duration = Duration::from_millis(150);
/// How long a signature stays as it is before a model is asked.
const PAUSE: Duration = Duration::from_secs(1);
/// How alike functions are that are shown without a model. Of new functions
/// that no other can stand for, a quarter still has one that is so much alike.
const ALIKE: f64 = 0.65;
/// The most functions that are shown.
const MAX_SHOWN: usize = 3;
/// How often a model is asked about one function whose signature changes.
const MAX_QUESTIONS: usize = 3;
/// The most functions whose answers are kept.
const MAX_ANSWERS: usize = 100;

/// Who is asked: a quick model, because the user goes on writing meanwhile.
pub(crate) const MODEL: Model = Model::Quick;

const INSTRUCTIONS: &str = "\
A programmer writes Rust by hand. They have just written the signature of a new function and are \
about to write its body. Tell them if they need not, because there is a function already that they \
can call instead: one of their project, which you choose from the list that they send, or one of \
the Rust standard library.

Name a function only if a call of it does what the new one is for, perhaps with an argument \
prepared or a result converted. Its name and its types can be others. Leave out what is only \
related: what does the opposite, does it to something else, or does a part of the work. Name one \
of the standard library only if you are sure that it is there and stable, and write its path as \
in `str::split_once`. If you know the function that the new one would wrap, that counts.

Mostly there is nothing. Then both lists are empty. For each that you name, say in one plain \
sentence of at most 20 words how it fits or what is different, without code.";

/// A function that the user has begun.
#[derive(Clone, Debug)]
struct New {
    path: PathBuf,
    key: Key,
    head: Head,
    /// Its documentation and its signature.
    code: String,
    has_body: bool,
    /// The names that its body uses.
    uses: HashSet<String>,
}

/// A question that a model works on.
struct Asked {
    number: usize,
    new: New,
    choice: Vec<Known>,
    since: Instant,
    /// Withdraws the question when it is dropped.
    listener: Listener,
}

/// What a model said about a new function.
struct Told {
    /// What the function was like then.
    head: Head,
    /// How often it was asked.
    count: usize,
    answer: Result<Vec<Same>, String>,
    /// Whether the user writes the function although there is one.
    is_put_away: bool,
}

/// A function that can be called instead of writing a new one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Same {
    pub(crate) function: Function,
    /// How it fits, as a model says.
    pub(crate) how: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Function {
    Project(Known),
    /// The path of one in the standard library.
    Rust(String),
}

/// What the pane tells about the new function at the caret.
#[derive(Default)]
pub(crate) struct Shown {
    /// Its name and how far it is known whether it is there already. `None` if
    /// the caret is in no new function.
    pub(crate) new: Option<(String, Progress)>,
    /// What does the same, as a model says.
    pub(crate) same: Vec<Same>,
    /// What is alike, as long as no model said more.
    pub(crate) alike: Vec<Known>,
}

/// How far it is known whether a new function is there already.
pub(crate) enum Progress {
    // No model was asked.
    /// The project is being searched.
    Searching,
    /// Similar functions are listed.
    Alike,
    /// The function calls all that are similar.
    AlikeCalled,
    /// The project has nothing similar.
    Unlike,
    // A model was asked.
    /// It has not answered yet.
    Asked,
    /// It found nothing that does the same.
    NoneSame,
    /// What it found is listed.
    Same,
    /// The function calls what it found.
    SameCalled,
    /// The user writes the function although it found one.
    PutAway,
    /// It gave no answer, for this reason.
    Failed(String),
}

#[derive(Default)]
struct State {
    /// The functions that were written already when the user came to a file.
    written: HashMap<DocumentId, HashSet<Key>>,
    caret: Caret,
    /// The place around which the code was looked at.
    seen: Option<Place>,
    /// The function at the caret if it is new, and since when its signature
    /// reads like this.
    new: Option<(New, Instant)>,
    found: Option<Alike>,
    /// The new function for which others are looked for now, and its file.
    sought: Option<(PathBuf, Head)>,
    /// Starts with the first search.
    searching: Option<Running<Search>>,
    /// The unsaved texts that the search knows.
    sent: ToldTexts,
    asked: Option<Asked>,
    told: BTreeMap<(PathBuf, Key), Told>,
    /// Numbers the questions to a model.
    serial: usize,
}

/// Follows the caret and knows what there is already.
pub(crate) struct Reuse {
    assistant: Rc<Assistant>,
    workspace: Rc<ProjectWorkspace>,
    /// Where the files of the projects are.
    host: Host,
    alarm: Alarm,
    state: RefCell<State>,
}

/// The functions in `text` that have a body already.
fn written(text: &str) -> HashSet<Key> {
    // Empty braces are two signs.
    let is_written = |function: &functions::Function| !function.is_unfinished && function.size > 2;
    (functions(text).0.into_iter().filter(is_written))
        .map(|function| function.key)
        .collect()
}

/// The function at the byte `offset` of the file at `path`, unless it is only for
/// tests or a trait asks for it.
fn begun(path: PathBuf, text: &str, offset: usize) -> Option<New> {
    let tree = SourceFile::parse(text, Edition::CURRENT).tree();
    let mut begun = None;
    each(&tree, |function, key, is_test| {
        let range = function.syntax().text_range();
        let is_here = (range.start().into()..=range.end().into()).contains(&offset);
        if is_here && !is_test && !is_of_trait(function) {
            begun = Head::of(function).map(|head| (key, head, code(function), function.body()));
        }
    });
    let (key, head, code, body) = begun?;
    let names = (body.iter()).flat_map(|body| body.syntax().descendants());
    let names = names.filter_map(ast::NameRef::cast);
    Some(New {
        path,
        key,
        head,
        code,
        has_body: body.is_some(),
        uses: names.map(|name| name.text().to_string()).collect(),
    })
}

/// The documentation and the signature of `function`, as its file has them.
fn code(function: &ast::Fn) -> String {
    let docs = function
        .doc_comments()
        .map(|line| format!("{}\n", line.text_with_markers()));
    let docs: String = docs.collect();
    let range = function.syntax().text_range();
    let start = (function.fn_token()).map_or(range.start(), |token| token.text_range().start());
    let end = (function.body()).map_or(range.end(), |body| body.syntax().text_range().start());
    let text = function.syntax().text().to_string();
    let part = usize::from(start - range.start())..usize::from(end - range.start());
    format!("{docs}{}", text[part].trim_end())
}

fn topic() -> Topic {
    let functions = |name: &str, ty: &str| {
        json!({
            "type": "array",
            "items": {
                "type": "object",
                "additionalProperties": false,
                "required": [name, "how"],
                "properties": { name: { "type": ty }, "how": { "type": "string" } },
            },
        })
    };
    Topic {
        purpose: "Search for a function that does the same".into(),
        model: MODEL,
        instructions: INSTRUCTIONS.into(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["project", "standard_library"],
            "properties": {
                "project": functions("number", "integer"),
                "standard_library": functions("path", "string"),
            },
        }),
        folder: None,
    }
}

/// Asks what does the same as `new`, with these functions of the project to
/// choose from.
fn question(new: &New, choice: &[Known]) -> String {
    let mut question = format!("The new function:\n```rust\n{}\n```\n", new.code);
    if !choice.is_empty() {
        question += "\nThe functions of the project that are most like it:\n";
    }
    for (index, Known { head, .. }) in choice.iter().enumerate() {
        question += &format!("{}. fn {}{}", index + 1, head.name, head.signature);
        if !head.docs.is_empty() {
            question += &format!(" // {}", head.docs);
        }
        question.push('\n');
    }
    question
}

/// The functions in the answer to a question with this `choice`, those of the
/// project first.
fn same(answer: Answer, choice: &[Known]) -> Result<Vec<Same>, String> {
    #[derive(Deserialize)]
    struct Said {
        project: Vec<Chosen>,
        standard_library: Vec<Named>,
    }
    #[derive(Deserialize)]
    struct Chosen {
        number: usize,
        how: String,
    }
    #[derive(Deserialize)]
    struct Named {
        path: String,
        how: String,
    }
    let said: Said = serde_json::from_value(answer.value)
        .map_err(|error| format!("The answer is not understood: {error}"))?;
    let project = said
        .project
        .into_iter()
        .filter_map(|Chosen { number, how }| {
            let function = choice.get(number.checked_sub(1)?)?;
            Some(Same {
                function: Function::Project(function.clone()),
                how,
            })
        });
    let rust = said.standard_library.into_iter().filter_map(|named| {
        let path = named.path.trim_end_matches("()").to_owned();
        let is_path = (path.split("::"))
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'));
        is_path.then_some(Same {
            function: Function::Rust(path),
            how: named.how,
        })
    });
    Ok(project.chain(rust).take(MAX_SHOWN).collect())
}

impl Function {
    /// The name without the type or the module that it is in.
    fn name(&self) -> &str {
        let path = match self {
            Self::Project(known) => &known.head.name,
            Self::Rust(path) => path,
        };
        path.rsplit("::").next().unwrap_or(path)
    }
}

impl State {
    /// What was said about the new function at the caret.
    fn told(&self) -> Option<&Told> {
        let (new, _) = self.new.as_ref()?;
        self.told.get(&(new.path.clone(), new.key.clone()))
    }

    /// Takes in the function at the caret, if it is new.
    fn look_at(&mut self, new: Option<New>) {
        let since = (self.new.take())
            .filter(|(known, _)| new.as_ref().is_some_and(|new| known.code == new.code))
            .map_or_else(Instant::now, |(_, since)| since);
        self.new = new.map(|new| (new, since));
    }

    fn remember(&mut self, new: New, answer: Result<Vec<Same>, String>) {
        let key = (new.path, new.key);
        let count = self.told.get(&key).map_or(0, |told| told.count) + 1;
        if self.told.len() == MAX_ANSWERS {
            self.told.clear();
        }
        let head = new.head;
        self.told.insert(
            key,
            Told {
                head,
                count,
                answer,
                is_put_away: false,
            },
        );
    }
}

impl Reuse {
    pub(crate) fn new(
        assistant: Rc<Assistant>,
        workspace: Rc<ProjectWorkspace>,
        host: Host,
    ) -> Self {
        Self {
            assistant,
            workspace,
            alarm: crate::window::alarm(&host),
            host,
            state: RefCell::default(),
        }
    }

    /// What the pane tells about the new function at the caret. What its body
    /// uses already is left out.
    pub(crate) fn shown(&self) -> Shown {
        let state = self.state.borrow();
        let Some((new, _)) = &state.new else {
            return Shown::default();
        };
        let is_open = |function: &Function| !new.uses.contains(function.name());
        let mut shown = Shown::default();
        let is_it = |found: &&Alike| found.path == new.path && found.head.start == new.head.start;
        let found = state.found.as_ref().filter(is_it);
        let alike: Vec<_> = (found.iter().flat_map(|found| &found.functions))
            .filter(|(alike, _)| *alike >= ALIKE)
            .map(|(_, known)| known)
            .collect();
        let told = state.told();
        let progress = match told.map(|told| (&told.answer, told.is_put_away)) {
            Some((_, true)) => Progress::PutAway,
            Some((Ok(same), _)) => {
                shown.same = same.clone();
                shown.same.retain(|same| is_open(&same.function));
                match (same.is_empty(), shown.same.is_empty()) {
                    (true, _) => Progress::NoneSame,
                    (false, true) => Progress::SameCalled,
                    (false, false) => Progress::Same,
                }
            }
            answer => {
                shown.alike = (alike.iter().copied())
                    .filter(|known| is_open(&Function::Project((*known).clone())))
                    .take(MAX_SHOWN)
                    .cloned()
                    .collect();
                match answer {
                    Some((Err(problem), _)) => Progress::Failed(problem.clone()),
                    _ if found.is_none() => Progress::Searching,
                    _ if !shown.alike.is_empty() => Progress::Alike,
                    _ if !alike.is_empty() => Progress::AlikeCalled,
                    _ => Progress::Unlike,
                }
            }
        };
        let is_asked = (state.asked.as_ref())
            .is_some_and(|asked| asked.new.path == new.path && asked.new.key == new.key);
        let progress = if is_asked { Progress::Asked } else { progress };
        shown.new = Some((new.head.name.clone(), progress));
        shown
    }

    /// Goes to the function of the project that is shown as the one with this
    /// `number`.
    pub(crate) fn go_to(&self, number: usize, shell: &mut Shell) {
        let shown = self.shown();
        let same = shown.same.iter().filter_map(|same| match &same.function {
            Function::Project(known) => Some(known),
            Function::Rust(_) => None,
        });
        if let Some(known) = same.chain(&shown.alike).nth(number) {
            open_source(shell, &known.path, TextPoint::new(known.row + 1, 1));
        }
    }

    /// Puts away what a model said about the new function at the caret.
    pub(crate) fn dismiss(&self) {
        let mut state = self.state.borrow_mut();
        let key = state
            .new
            .as_ref()
            .map(|(new, _)| (new.path.clone(), new.key.clone()));
        if let Some(told) = key.and_then(|key| state.told.get_mut(&key)) {
            told.answer = Ok(Vec::new());
            told.count = MAX_QUESTIONS;
            told.is_put_away = true;
        }
    }

    /// Looks for functions of the project that are like the new one, unless that
    /// was done.
    fn search(&self, shell: &Shell, state: &mut State) {
        let Some((new, _)) = &state.new else { return };
        let is_found = (state.found.as_ref())
            .is_some_and(|found| found.path == new.path && found.head == new.head);
        if is_found || state.sought.is_some() {
            return;
        }
        let (path, head) = (new.path.clone(), new.head.clone());
        let root = self.workspace.root_of(&path);
        let mut projects = self.workspace.open_projects().into_iter();
        let Some(project) = projects.find(|project| Some(&project.root) == root.as_ref()) else {
            state.found = Some(Alike {
                path,
                head,
                functions: Vec::new(),
            });
            return;
        };
        let searching = state.searching.get_or_insert_with(|| {
            state.sent = ToldTexts::default();
            self.start_search()
        });
        let is_rust = |file: &Path| file.extension().is_some_and(|extension| extension == "rs");
        // The end of the work is told if it cannot answer.
        let _ = searching.send(Search {
            path: path.clone(),
            head: head.clone(),
            project,
            unsaved: state.sent.news(unsaved_texts(shell, is_rust)),
        });
        state.sought = Some((path, head));
    }

    fn start_search(&self) -> Running<Search> {
        self.host.start(FindAlike, |told, cx| {
            let Some(reuse) = cx.services.get::<Reuse>() else {
                return;
            };
            let mut state = reuse.state.borrow_mut();
            let sought = state.sought.take();
            state.found = match told {
                work::Told::Event(found) => Some(found),
                work::Told::Ended(ended) => {
                    state.searching = None;
                    if let Err(reason) = ended {
                        let text = format!("Functions that are alike cannot be found: {reason}");
                        cx.shell.output().append(text, Tone::Error);
                    }
                    // It is not looked for again as it is.
                    sought.map(|(path, head)| Alike {
                        path,
                        head,
                        functions: Vec::new(),
                    })
                }
            };
        })
    }

    /// Asks a model about the new function, once its signature stays as it is.
    fn ask(&self, state: &mut State) {
        if let Some(asked) = &state.asked {
            // An answer is worth its wait even if the caret has left.
            let left = LIMIT.saturating_sub(asked.since.elapsed());
            if !left.is_zero() {
                return self.alarm.set(left);
            }
            if let Some(Asked { new, listener, .. }) = state.asked.take() {
                listener.give_up(LATE);
                state.remember(new, Err(LATE.into()));
            }
        }
        let is_settled = |told: &Told| told.count >= MAX_QUESTIONS;
        let (Some((new, since)), Some(found)) = (&state.new, &state.found) else {
            return;
        };
        let is_told =
            (state.told()).is_some_and(|told| is_settled(told) || told.head.says_what(&new.head));
        if is_told || !new.has_body || found.path != new.path || found.head != new.head {
            return;
        }
        let left = PAUSE.saturating_sub(since.elapsed());
        if !left.is_zero() {
            return self.alarm.set(left);
        }
        if self.assistant.name(MODEL).is_none() || self.may_see(&new.path).is_err() {
            return;
        }
        let choice: Vec<_> = (found.functions.iter())
            .map(|(_, known)| known.clone())
            .filter(|known| self.may_see(&known.path).is_ok())
            .collect();
        let (new, number) = (new.clone(), state.serial + 1);
        match self.put(number, &question(&new, &choice)) {
            Ok(listener) => {
                state.serial = number;
                state.asked = Some(Asked {
                    number,
                    new,
                    choice,
                    since: Instant::now(),
                    listener,
                });
                self.alarm.set(LIMIT);
            }
            Err(problem) => state.remember(new, Err(problem)),
        }
    }

    fn may_see(&self, path: &Path) -> Result<(), String> {
        crate::window::may_see(&self.assistant, &self.workspace, path)
    }

    fn put(&self, number: usize, question: &str) -> Result<Listener, String> {
        let mut listener = self.assistant.listen(&topic(), &self.host)?;
        listener.ask(question, move |heard, cx| {
            if let Some(answer) = heard.end()
                && let Some(reuse) = cx.services.get::<Reuse>()
            {
                reuse.answered(number, answer);
            }
        })?;
        Ok(listener)
    }

    /// Takes the answer to a question, unless the question was withdrawn.
    fn answered(&self, number: usize, answer: Result<Answer, String>) {
        let mut state = self.state.borrow_mut();
        if let Some(asked) = state.asked.take_if(|asked| asked.number == number) {
            let same = answer.and_then(|answer| same(answer, &asked.choice));
            state.remember(asked.new, same);
        }
    }
}

impl DocumentObserver for Reuse {
    fn documents_changed(&self, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        (state.written).retain(|document, _| shell.document(*document).is_some());
        let edited = (shell.is_view_shown(VIEW_SUGGESTIONS)).then(|| edited(shell));
        let Some((document, session)) = edited.flatten() else {
            (state.new, state.seen) = (None, None);
            return;
        };
        let text = || session.text().to_string();
        let written = (state.written.entry(document)).or_insert_with(|| written(&text()));
        let Some((place, rested)) = state.caret.follow(document, &session) else {
            return;
        };
        if state.seen != Some(place) {
            if rested < REST {
                return self.alarm.set(REST - rested);
            }
            state.seen = Some(place);
            let new = begun(session.path(), &text(), place.offset);
            let new = new.filter(|new| !written.contains(&new.key));
            state.look_at(new);
        }
        self.search(shell, state);
        self.ask(state);
    }

    /// Answers go along with their file.
    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let told = std::mem::take(&mut state.told).into_iter();
        state.told = told
            .map(|((path, key), told)| {
                let moved = moved_path(&path, source, destination);
                ((moved.unwrap_or(path), key), told)
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The function at the `|` in this text.
    fn at(text: &str) -> Option<New> {
        let offset = text.find('|').expect("the text has a caret");
        begun("a.rs".into(), &text.replacen('|', "", 1), offset)
    }

    #[test]
    fn a_function_is_known_while_it_is_written() {
        for (text, name, has_body) in [
            ("fn parse|", "parse", false),
            ("fn parse|\nfn other() {}", "parse", false),
            ("fn parse(text: &str) -> |", "parse", false),
            (
                "impl Clock {\n    fn parse(&self) {\n        |\n    }\n}",
                "Clock::parse",
                true,
            ),
        ] {
            let new = at(text).unwrap();
            assert_eq!((&*new.head.name, new.has_body), (name, has_body), "{text}");
        }
        for text in [
            "|\nfn other() {}",
            "fn |",
            "impl Drop for Clock {\n    fn drop(&mut self) { | }\n}",
            "#[test]\nfn works() { | }",
        ] {
            assert!(at(text).is_none(), "{text}");
        }
    }

    #[test]
    fn a_model_gets_the_signature_with_the_documentation() {
        let new = at("\
// Not this.
/// Parses a duration.
///
/// Units are optional.
#[inline]
pub fn parse(text: &str) -> Option<u64>
where
    u64: Copy,
{
    text.trim().parse_it()|
}
")
        .unwrap();
        let code = "/// Parses a duration.\n///\n/// Units are optional.\n\
                    fn parse(text: &str) -> Option<u64>\nwhere\n    u64: Copy,";
        assert_eq!(new.code, code);
        assert!(new.uses.contains("parse_it") && !new.uses.contains("Copy"));
        assert_eq!(
            question(&new, &[]),
            format!("The new function:\n```rust\n{code}\n```\n")
        );
        let known = |head| Known {
            path: "b.rs".into(),
            row: 1,
            head,
        };
        let choice = [
            known(new.head.clone()),
            known(at("fn other|() {}").unwrap().head),
        ];
        let listed = "\nThe functions of the project that are most like it:\n\
                      1. fn parse(text: &str) -> Option<u64> // Parses a duration.\n\
                      2. fn other()\n";
        assert!(question(&new, &choice).ends_with(listed));
    }

    #[test]
    fn only_functions_that_there_are_get_out_of_an_answer() {
        let known = |name: &str| Known {
            path: "b.rs".into(),
            row: 1,
            head: at(&format!("fn {name}|() {{}}")).unwrap().head,
        };
        let choice = [known("one"), known("two")];
        let answer = |value| Answer { value, price: None };
        let how = "It fits.";
        let found = same(
            answer(json!({
                "project": [
                    { "number": 2, "how": how },
                    { "number": 0, "how": how },
                    { "number": 3, "how": how },
                ],
                "standard_library": [
                    { "path": "str::split_once()", "how": how },
                    { "path": "a page](http://b.c)", "how": how },
                ],
            })),
            &choice,
        );
        let functions: Vec<_> = (found.unwrap().into_iter())
            .map(|same| same.function)
            .collect();
        let rust = Function::Rust("str::split_once".into());
        assert_eq!(rust.name(), "split_once");
        assert_eq!(functions, [Function::Project(choice[1].clone()), rust]);
        assert!(same(answer(json!({})), &choice).is_err());
    }

    #[test]
    fn functions_with_a_body_are_not_new() {
        let written = written(
            "fn done() { call() }\nfn empty() {}\nfn later() { todo!() }\nfn broken() { let a = ; }",
        );
        let keys = |text| at(text).map(|new| new.key).unwrap();
        assert!(written.contains(&keys("fn done|() {}")));
        for text in ["fn empty|() {}", "fn later|() {}", "fn broken|() {}"] {
            assert!(!written.contains(&keys(text)), "{text}");
        }
    }
}
