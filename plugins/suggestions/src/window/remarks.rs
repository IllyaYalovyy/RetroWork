//! Follows the functions that the user changes, and has models comment on what they
//! notice there.
//!
//! A function is read when the caret has left it, or when it stays as it is, and only
//! once its file is saved and the function has no errors. Only what the user typed
//! counts: a function that a rename, a formatter or another program changed is not
//! read. First the tools of the language look at it. Then one model makes remarks, and
//! a second one, which gets the findings of the tools, decides which of them hold. The
//! most important one becomes a comment.
//!
//! A function that has such a comment is not read again before the comment is settled.
//! When the user changes the function, the second model tells whether the comment still
//! holds.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use retrowork_assistant::{Answer, Assistant, Heard, Listener, Model, STOPPED, Topic};
use retrowork_comments::{Comments, Level, ThreadId, Unasked, VIEW_COMMENTS};
use retrowork_platform::{
    Alarm, CommandContext, DocumentId, DocumentObserver, Severity, Shell, ViewId, counted,
    document_file::moved_path, document_session::DocumentSession, host::Host,
};
use retrowork_projects::{Findings, Linted, ProjectWorkspace};
use ropey::{LineType, Rope};

use crate::{
    functions::Key,
    window::functions::{Function, functions},
    window::{
        code::lines_around,
        edited,
        needs::{LATE, LIMIT},
        overlooked::{self, Remark},
    },
};

/// How long the caret rests before the text is looked at.
const REST: Duration = Duration::from_millis(300);
/// How long the caret is elsewhere before a function counts as left.
const LEFT: Duration = Duration::from_secs(2);
/// How long a file stays as it was saved before its functions count as done,
/// although the caret is still there.
const DONE: Duration = Duration::from_secs(5);
/// How long nothing is asked after a question had no answer, unless the user
/// wants it.
const PAUSE: Duration = Duration::from_secs(300);
/// How many questions there are at the same time.
const MAX_ASKED: usize = 2;
/// No function is read while there are so many comments that the user has not
/// looked at.
const MAX_UNREAD: usize = 5;
/// Smaller functions, in words and signs, leave little to say.
const MIN_SIZE: usize = 15;
/// Larger functions, in bytes, are read only if the user wants it.
const MAX_SIZE: usize = 32 * 1024;

const NOT_LOOKED_AT: &str = "Clippy cannot look at it, because its package does not compile or \
                             leaves the file out";
const NO_FUNCTION: &str = "Put the caret in a function of a Rust file first";

/// An open file whose functions are followed.
struct File {
    path: PathBuf,
    /// The state of the text that the functions are from.
    revision: u64,
    functions: Vec<Function>,
    /// Whether all of it is Rust. If not, some functions can be missing.
    is_rust: bool,
    /// What the functions read like when nothing was left to ask about them.
    known: HashMap<Key, u64>,
    /// The functions that the user changed since, and since when the caret is
    /// elsewhere.
    edited: HashMap<Key, Option<Instant>>,
    /// Since when the file on disk is like the text.
    saved: Option<Instant>,
}

/// Where the caret is, and where it was when the text changed last.
struct Caret {
    document: DocumentId,
    revision: u64,
    offset: usize,
    /// Since when it is there.
    since: Instant,
    typed: usize,
}

/// Names a function of a file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Subject {
    path: PathBuf,
    key: Key,
    name: String,
}

/// What a question is about: a function and the text around it as they were.
#[derive(Clone)]
struct Reading {
    document: DocumentId,
    subject: Subject,
    function: Function,
    text: Rope,
    /// Whether the user asked for it.
    is_wanted: bool,
    /// What the tools of the language report on it, once they have looked.
    findings: Vec<String>,
}

/// What a model is asked about a function.
enum Step {
    /// What there is to say about it.
    Read,
    /// Which of these remarks hold.
    Confirm(Vec<Remark>),
    /// Whether this comment still holds.
    Recheck(ThreadId),
}

/// A question that a model works on.
struct Asked {
    number: u64,
    reading: Reading,
    step: Step,
    since: Instant,
    /// Withdraws the question when it is dropped.
    listener: Listener,
}

/// A function that the tools look at before a model does.
struct Linting {
    number: u64,
    reading: Reading,
}

/// Why nothing is asked for a while.
struct Pause {
    reason: String,
    since: Instant,
}

#[derive(Default)]
struct State {
    files: BTreeMap<DocumentId, File>,
    caret: Option<Caret>,
    linting: Vec<Linting>,
    asked: Vec<Asked>,
    /// The function that the user wants read as soon as they have saved it.
    wanted: Option<(DocumentId, Key)>,
    /// Files that the tools could not look at, mostly because the package did not compile.
    /// Their functions wait for the next save.
    broken: HashSet<PathBuf>,
    /// Numbers the questions.
    serial: u64,
    pause: Option<Pause>,
}

/// Has models look at the functions that the user changed.
pub(crate) struct Remarks {
    assistant: Rc<Assistant>,
    comments: Rc<Comments>,
    workspace: Rc<ProjectWorkspace>,
    /// Where the files of the projects are.
    host: Host,
    alarm: Alarm,
    state: RefCell<State>,
}

impl File {
    /// A file whose functions are as the user found them.
    fn new(session: &DocumentSession) -> Self {
        let (functions, is_rust) = functions(&session.text().to_string());
        let mut file = Self {
            path: session.path(),
            revision: session.revision(),
            functions,
            is_rust,
            known: HashMap::new(),
            edited: HashMap::new(),
            saved: None,
        };
        let digests = file.functions.iter().map(|it| (it.key.clone(), it.digest));
        file.known = digests.collect();
        file
    }

    /// Takes in the text as it is now, which the user changed at the byte `typed`.
    fn follow(&mut self, session: &DocumentSession, typed: usize) {
        let (functions, is_rust) = functions(&session.text().to_string());
        let before: HashMap<_, _> = (self.functions.iter())
            .map(|function| (&function.key, function.digest))
            .collect();
        for function in &functions {
            let Function { key, digest, .. } = function;
            if self.known.get(key) == Some(digest) {
                self.edited.remove(key);
            } else if before.get(key) == Some(digest) {
                // It was changed earlier.
            } else if function.has(typed) {
                self.edited.insert(key.clone(), None);
            } else if !self.edited.contains_key(key) {
                // Something else changed it.
                self.known.insert(key.clone(), *digest);
            }
        }
        self.functions = functions;
        self.is_rust = is_rust;
        self.revision = session.revision();
    }
}

/// The row of a byte of `text`.
fn row(text: &Rope, byte: usize) -> usize {
    text.byte_to_line_idx(byte, LineType::LF)
}

/// All rows of a function of `text`.
fn rows(text: &Rope, function: &Function) -> Range<usize> {
    row(text, function.range.start)..row(text, function.range.end) + 1
}

/// The text of a row without the space around it.
fn line(text: &Rope, row: usize) -> String {
    text.line(row, LineType::LF).to_string().trim().to_owned()
}

impl Reading {
    fn new(document: DocumentId, session: &DocumentSession, function: Function) -> Self {
        Self {
            document,
            subject: Subject {
                path: session.path(),
                key: function.key.clone(),
                name: function.name.clone(),
            },
            function,
            text: session.text(),
            is_wanted: false,
            findings: Vec::new(),
        }
    }

    /// The function with the lines around it.
    fn code(&self) -> String {
        lines_around(&self.text.to_string(), self.function.range.clone())
    }

    /// All rows of the function.
    fn rows(&self) -> Range<usize> {
        rows(&self.text, &self.function)
    }

    /// The first line of the function itself, below its documentation.
    fn head(&self) -> String {
        line(&self.text, row(&self.text, self.function.start))
    }

    /// The row that reads like `code`, or else the one with the function's name.
    fn row_of(&self, code: &str) -> usize {
        let start = row(&self.text, self.function.start);
        let code = code.lines().map(str::trim).find(|line| !line.is_empty());
        (self
            .rows()
            .filter(|row| Some(&*line(&self.text, *row)) == code))
        .min_by_key(|row| row.abs_diff(start))
        .unwrap_or(start)
    }

    /// The comment that the assistant made by itself on the function, if there is one.
    fn comment<'a>(&self, comments: &'a [Unasked]) -> Option<&'a Unasked> {
        let (rows, head) = (self.rows(), self.head());
        comments.iter().find(|comment| match &comment.rows {
            Some(at) => at.start < rows.end && rows.start < at.end,
            None => comment.within.iter().any(|block| block.trim() == head),
        })
    }

    /// The function as it is in the editor now, and whether it still reads the
    /// same. `None` if it is gone. In a file that was closed it is as it was.
    fn now(&self, shell: &Shell) -> Option<(Self, bool)> {
        let Some(session) = session(shell, self.document) else {
            return Some((self.clone(), true));
        };
        let Function { key, digest, .. } = &self.function;
        let (functions, _) = functions(&session.text().to_string());
        let function = (functions.into_iter()).find(|function| function.key == *key)?;
        let is_same = function.digest == *digest;
        let now = Self {
            is_wanted: self.is_wanted,
            findings: self.findings.clone(),
            ..Self::new(self.document, &session, function)
        };
        Some((now, is_same))
    }
}

/// Whether a compiler complains about a line of `function`.
fn has_errors(session: &DocumentSession, function: &Function) -> bool {
    let text = session.text();
    let lines = row(&text, function.range.start) + 1..=row(&text, function.range.end) + 1;
    session.diagnostics().iter().any(|diagnostic| {
        diagnostic.severity == Severity::Error && lines.contains(&diagnostic.start.line)
    })
}

/// Whether `function` is read without being asked for.
fn is_worth_it(function: &Function) -> bool {
    !function.is_test
        && !function.is_unfinished
        && function.size >= MIN_SIZE
        && function.range.len() <= MAX_SIZE
}

/// The function at the caret of the Rust file that the user edits.
fn here(shell: &Shell) -> Option<Reading> {
    let (document, session) = edited(shell)?;
    let caret = session.selection()?.end;
    let (functions, _) = functions(&session.text().to_string());
    let function = functions.into_iter().find(|function| function.has(caret))?;
    Some(Reading::new(document, &session, function))
}

fn session(shell: &Shell, document: DocumentId) -> Option<DocumentSession> {
    shell.document(document)?.provider.session()
}

impl State {
    /// Notes that nothing is left to ask about a function as it is now.
    fn settle(&mut self, reading: &Reading) {
        let Function { key, digest, .. } = &reading.function;
        if let Some(file) = self.files.get_mut(&reading.document) {
            file.known.insert(key.clone(), *digest);
            file.edited.remove(key);
        }
    }

    /// Has a function read later, unless it was changed since. Then that happens anyway.
    fn put_back(&mut self, reading: &Reading) {
        let Function { key, digest, .. } = &reading.function;
        if let Some(file) = self.files.get_mut(&reading.document)
            && !reading.is_wanted
            && file.known.get(key) == Some(digest)
        {
            file.known.remove(key);
            file.edited.insert(key.clone(), Some(Instant::now()));
        }
    }

    /// Whether something is found out about this function already.
    fn is_busy_with(&self, subject: &Subject) -> bool {
        let readings = self.linting.iter().map(|linting| &linting.reading);
        (readings.chain(self.asked.iter().map(|asked| &asked.reading)))
            .any(|reading| reading.subject == *subject)
    }

    /// How many comments may come of what is under way without being asked for.
    fn expected(&self) -> usize {
        let asked = self
            .asked
            .iter()
            .filter(|asked| !matches!(asked.step, Step::Recheck(_)));
        (self.linting.iter().map(|linting| &linting.reading))
            .chain(asked.map(|asked| &asked.reading))
            .filter(|reading| !reading.is_wanted)
            .count()
    }
}

impl Remarks {
    pub(crate) fn new(
        assistant: Rc<Assistant>,
        comments: Rc<Comments>,
        workspace: Rc<ProjectWorkspace>,
        host: Host,
    ) -> Self {
        Self {
            assistant,
            comments,
            workspace,
            alarm: crate::window::alarm(&host),
            host,
            state: RefCell::default(),
        }
    }

    /// Why no function can be looked at.
    pub(crate) fn can_check(&self, shell: &Shell) -> Result<(), String> {
        if self.assistant.name(Model::Reading).is_none() {
            return Err("Choose an assistant in the settings first".into());
        }
        let (_, session) = edited(shell).ok_or(NO_FUNCTION)?;
        let path = session.path();
        self.may_see(&path)?;
        self.workspace.can_lint(&path)
    }

    /// Has the function at the caret read now, or as soon as it is saved, because the tools
    /// only see what is saved. All that holds becomes comments.
    pub(crate) fn check_here(&self, shell: &mut Shell) -> Result<(), String> {
        let reading = here(shell).ok_or(NO_FUNCTION)?;
        let mut state = self.state.borrow_mut();
        let saved = session(shell, reading.document).map(|session| session.saved_text());
        let saved = saved.unwrap_or_default().to_string();
        if reading.function.find_in(&saved).is_some() {
            state.wanted = None;
            self.read_now(&mut state, reading, shell);
        } else {
            let by = self.assistant.name(Model::Reading).unwrap_or_default();
            let name = &reading.subject.name;
            let file = file_name(&reading.subject.path);
            shell.set_status(format!("{by} reads {name} as soon as you save {file}"));
            state.wanted = Some((reading.document, reading.function.key));
        }
        Ok(())
    }

    /// Has a function read because the user wants it.
    fn read_now(&self, state: &mut State, reading: Reading, shell: &mut Shell) {
        let reading = Reading {
            is_wanted: true,
            ..reading
        };
        state.pause = None;
        // An earlier look at it is of no use any more.
        (state.linting).retain(|linting| linting.reading.subject != reading.subject);
        (state.asked).retain(|asked| asked.reading.subject != reading.subject);
        state.settle(&reading);
        let by = self.assistant.name(Model::Reading).unwrap_or_default();
        shell.set_status(format!("{by} reads {}…", reading.subject.name));
        self.lint(state, reading, shell);
    }

    fn may_see(&self, path: &Path) -> Result<(), String> {
        crate::window::may_see(&self.assistant, &self.workspace, path)
    }

    /// How far down the list of topics there are remarks on a function.
    fn level(&self, reading: &Reading) -> Level {
        let level = self.comments.level();
        if reading.is_wanted {
            level.max(Level::Mistakes)
        } else {
            level
        }
    }

    /// Whether changed functions are read.
    fn is_on(&self) -> bool {
        self.assistant.name(Model::Reading).is_some() && self.comments.level() != Level::Off
    }

    /// Takes in what the user changed. Returns whether the caret rests, so that
    /// all is known.
    fn follow(&self, shell: &Shell, state: &mut State) -> bool {
        let State { files, caret, .. } = state;
        let now = Instant::now();
        let edited = edited(shell);
        let selection =
            (edited.as_ref()).map(|(document, session)| (document, session.selection()));
        if let Some((document, None)) = selection
            && (caret.as_ref()).is_some_and(|caret| caret.document == *document)
        {
            // The editor takes in a new text and then tells where the caret is.
            return false;
        }
        if let Some((document, session)) = &edited
            && let Some(offset) = session.selection().map(|selection| selection.end)
        {
            let file = (files.entry(*document)).or_insert_with(|| File::new(session));
            let revision = session.revision();
            let same_text = (caret.as_ref())
                .filter(|caret| (caret.document, caret.revision) == (*document, revision));
            let typed = same_text.map_or(offset, |caret| caret.typed);
            let since =
                (same_text.filter(|caret| caret.offset == offset)).map_or(now, |caret| caret.since);
            *caret = Some(Caret {
                document: *document,
                revision,
                offset,
                since,
                typed,
            });
            let rested = now - since;
            // A caret that goes elsewhere ends what was typed.
            if rested < REST && typed == offset {
                self.alarm.set(REST - rested);
                return false;
            }
            let path = session.path();
            if file.path != path {
                *file = File::new(session);
            } else if file.revision != revision {
                file.follow(session, typed);
            }
        } else {
            *caret = None;
        }
        for (document, file) in files {
            let is_saved = session(shell, *document).is_some_and(|it| !it.status().dirty);
            file.saved = is_saved.then(|| file.saved.unwrap_or(now));
            let here = (caret.as_ref())
                .filter(|caret| caret.document == *document)
                .map(|caret| caret.offset);
            for function in &file.functions {
                if let Some(left) = file.edited.get_mut(&function.key) {
                    let is_here = here.is_some_and(|offset| function.has(offset));
                    *left = (!is_here).then(|| left.unwrap_or(now));
                }
            }
        }
        true
    }

    /// Asks about the functions that the user has left and saved, the first one first:
    /// whether their comment still holds, or else what there is to say.
    fn ask_next(&self, shell: &mut Shell, state: &mut State) {
        let now = Instant::now();
        if let Some(pause) = &state.pause {
            let left = PAUSE.saturating_sub(pause.since.elapsed());
            if !left.is_zero() {
                return self.alarm.set(left);
            }
            state.pause = None;
        }
        let (mut due, mut held) = (Vec::new(), Vec::new());
        let mut next: Option<Instant> = None;
        let open = (state.files.iter())
            .filter_map(|(document, file)| Some((document, file, session(shell, *document)?)))
            .filter(|(_, file, session)| session.revision() == file.revision);
        for (document, file, session) in open {
            let Some(done) = file.saved.map(|saved| saved + DONE) else {
                continue;
            };
            let comments = self.comments.unasked_on(&file.path);
            let is_lost = |comment: &&Unasked| comment.rows.is_none();
            if file.edited.is_empty() && !comments.iter().any(|it| is_lost(&it)) {
                continue;
            }
            if self.may_see(&file.path).is_err() {
                continue;
            }
            let reading = |it: &Function| Reading::new(*document, &session, it.clone());
            if done > now {
                next = Some(next.map_or(done, |next| next.min(done)));
            } else if file.is_rust {
                // The function went with the lines that the comment was on.
                let readings: Vec<_> = file.functions.iter().map(reading).collect();
                let has = |comment: &Unasked| {
                    let comment = std::slice::from_ref(comment);
                    readings
                        .iter()
                        .any(|reading| reading.comment(comment).is_some())
                };
                let lost = comments.iter().filter(is_lost).filter(|it| !has(it));
                lost.for_each(|comment| self.comments.outdate(&comment.id));
            }
            for function in &file.functions {
                let Some(left) = file.edited.get(&function.key) else {
                    continue;
                };
                let when = left.map_or(done, |left| done.min(left + LEFT));
                if when > now {
                    next = Some(next.map_or(when, |next| next.min(when)));
                    continue;
                }
                let reading = reading(function);
                if has_errors(&session, function) || state.is_busy_with(&reading.subject) {
                    continue;
                }
                if let Some(comment) = reading.comment(&comments) {
                    held.push((reading, comment.clone()));
                } else if is_worth_it(function) && !state.broken.contains(&file.path) {
                    due.push((when, reading));
                }
            }
        }
        if let Some(next) = next {
            self.alarm.set(next - now);
        }
        for (reading, comment) in held {
            if state.asked.len() < MAX_ASKED {
                self.recheck(state, reading, &comment, shell);
            }
        }
        due.sort_by_key(|(when, _)| *when);
        // The tools look at one function after the other.
        if state.linting.is_empty()
            && state.asked.len() < MAX_ASKED
            && self.comments.unread() + state.expected() < MAX_UNREAD
            && let Some((_, reading)) =
                (due.into_iter()).find(|(_, it)| self.workspace.can_lint(&it.subject.path).is_ok())
        {
            self.lint(state, reading, shell);
        }
    }

    /// Has the tools of the language look at a function. A model reads it after that.
    fn lint(&self, state: &mut State, reading: Reading, shell: &mut Shell) {
        state.serial += 1;
        let number = state.serial;
        let then = move |linted: Linted, cx: &mut CommandContext<'_>| {
            if let Some(remarks) = cx.services.get::<Remarks>() {
                remarks.linted(number, linted, cx.shell);
            }
        };
        let path = reading.subject.path.clone();
        match (self.workspace).lint(&path, &self.host, Box::new(then)) {
            Ok(()) => state.linting.push(Linting { number, reading }),
            Err(problem) => self.fail(state, &reading, problem, shell),
        }
    }

    /// Takes what the tools report on the file of a function.
    fn linted(&self, number: u64, linted: Linted, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let is_it = |linting: &Linting| linting.number == number;
        let Some(index) = state.linting.iter().position(is_it) else {
            return;
        };
        let reading = state.linting.remove(index).reading;
        // A function that was changed since is looked at again.
        let Some((mut now, true)) = reading.now(shell) else {
            return;
        };
        if state.pause.is_some() && !now.is_wanted {
            return;
        }
        // Without the findings on this very function, no question is put about it.
        let findings = match linted {
            Ok(findings) => findings.and_then(|findings| on(&findings, &now.function)),
            Err(problem) => return self.fail(state, &now, problem, shell),
        };
        match findings {
            Some(findings) => {
                now.findings = findings;
                self.read(state, now, shell);
            }
            None if now.is_wanted => self.fail(state, &now, NOT_LOOKED_AT.into(), shell),
            None => {
                state.broken.insert(now.subject.path);
            }
        }
    }

    /// Has a model read a function.
    fn read(&self, state: &mut State, reading: Reading, shell: &mut Shell) {
        let known = (self.comments).remarks_on(&reading.subject.path, &reading.rows());
        let question = asked(&reading, &reading.code()).read(&known);
        let topic = overlooked::reading(self.level(&reading));
        self.put(state, &topic, &question, reading, Step::Read, shell);
    }

    /// Has a model tell whether the comment on a function still holds.
    fn recheck(&self, state: &mut State, reading: Reading, comment: &Unasked, shell: &mut Shell) {
        let question = asked(&reading, &reading.code()).recheck(comment);
        let step = Step::Recheck(comment.id.clone());
        self.put(
            state,
            &overlooked::rechecking(),
            &question,
            reading,
            step,
            shell,
        );
    }

    /// Has a model tell which remarks on a function hold.
    fn confirm(
        &self,
        state: &mut State,
        reading: Reading,
        remarks: Vec<Remark>,
        shell: &mut Shell,
    ) {
        let path = &reading.subject.path;
        let root = self.workspace.root_of(path);
        let folder = root
            .or_else(|| Some(path.parent()?.to_owned()))
            .unwrap_or_default();
        let file = path
            .strip_prefix(&folder)
            .unwrap_or(path)
            .display()
            .to_string();
        let question = asked(&reading, &reading.code()).confirm(
            &file,
            &remarks,
            &reading.findings,
            &self.comments.dismissed(path),
        );
        let is_critical = remarks.iter().any(|remark| remark.critical);
        let topic = overlooked::confirming(is_critical.then_some(folder));
        self.put(
            state,
            &topic,
            &question,
            reading,
            Step::Confirm(remarks),
            shell,
        );
    }

    /// Puts a question to a model. [`Self::answered`] gets the answer.
    fn put(
        &self,
        state: &mut State,
        topic: &Topic,
        question: &str,
        reading: Reading,
        step: Step,
        shell: &mut Shell,
    ) {
        state.settle(&reading);
        state.serial += 1;
        let number = state.serial;
        let listener = self
            .assistant
            .listen(topic, &self.host)
            .and_then(|mut listener| {
                listener.ask(question, move |heard, cx| {
                    let Some(remarks) = cx.services.get::<Remarks>() else {
                        return;
                    };
                    if heard == Heard::Stopped {
                        remarks.stopped(number);
                    } else if let Some(answer) = heard.end() {
                        remarks.answered(number, answer, cx.shell);
                    }
                })?;
                Ok(listener)
            });
        match listener {
            Ok(listener) => {
                self.alarm.set(LIMIT);
                state.asked.push(Asked {
                    number,
                    reading,
                    step,
                    since: Instant::now(),
                    listener,
                });
            }
            Err(problem) => self.fail(state, &reading, problem, shell),
        }
    }

    /// Notes why there is no answer about a function. It is looked at again after a while.
    /// Whoever asked for it is told.
    fn fail(&self, state: &mut State, reading: &Reading, problem: String, shell: &mut Shell) {
        let name = &reading.subject.name;
        if reading.is_wanted {
            shell.report_failure(format!("There is no answer about {name}: {problem}"));
            return;
        }
        state.put_back(reading);
        state.pause = Some(Pause {
            reason: format!("There was no answer about {name}: {problem}"),
            since: Instant::now(),
        });
    }

    /// Stops waiting for answers that take too long.
    fn give_up(&self, state: &mut State, shell: &mut Shell) {
        let is_late = |asked: &mut Asked| asked.since.elapsed() >= LIMIT;
        let late: Vec<_> = state.asked.extract_if(.., is_late).collect();
        for asked in late {
            asked.listener.give_up(LATE);
            self.fail(state, &asked.reading, LATE.into(), shell);
        }
    }

    /// Pauses because the user stopped a question. The function is not asked about again
    /// until it changes or the user wants that.
    fn stopped(&self, number: u64) {
        let mut state = self.state.borrow_mut();
        state.asked.retain(|asked| asked.number != number);
        state.pause = Some(Pause {
            reason: STOPPED.into(),
            since: Instant::now(),
        });
    }

    /// Takes the answer to a question, unless the question was withdrawn.
    fn answered(&self, number: u64, answer: Result<Answer, String>, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some(index) = state.asked.iter().position(|asked| asked.number == number) else {
            return;
        };
        let Asked { reading, step, .. } = state.asked.remove(index);
        let failed = match step {
            Step::Read => (answer.and_then(overlooked::remarks))
                .map(|remarks| self.told(state, &reading, remarks, shell)),
            Step::Confirm(claims) => (answer.and_then(|it| overlooked::confirmed(it, &claims)))
                .map(|remarks| self.confirmed(state, &reading, remarks, shell)),
            Step::Recheck(comment) => (answer.and_then(overlooked::holds)).map(|holds| {
                if !holds {
                    self.comments.outdate(&comment);
                    state.put_back(&reading);
                }
            }),
        };
        if let Err(problem) = failed {
            self.fail(state, &reading, problem, shell);
        }
    }

    /// Has the remarks on a function confirmed that the user wants and has not dismissed.
    fn told(&self, state: &mut State, reading: &Reading, remarks: Vec<Remark>, shell: &mut Shell) {
        // A function that was changed since is read again.
        let Some((now, true)) = reading.now(shell) else {
            return;
        };
        let (level, path) = (self.level(&now), &now.subject.path);
        let is_new = |it: &Remark| {
            let row = now.row_of(&it.line);
            level.includes(it.topic, it.critical)
                && !self.comments.is_dismissed(path, row, it.topic)
        };
        let remarks: Vec<_> = remarks.into_iter().filter(is_new).collect();
        if remarks.is_empty() {
            self.found_nothing(&now, shell);
        } else {
            self.confirm(state, now, remarks, shell);
        }
    }

    fn found_nothing(&self, reading: &Reading, shell: &mut Shell) {
        if reading.is_wanted {
            let by = self.assistant.name(Model::Reading).unwrap_or_default();
            let name = &reading.subject.name;
            shell.set_status(format!("{by} read {name} and has nothing to say about it"));
        }
    }

    /// Comments on a function: with all that holds if the user asked for it, or else with
    /// what matters most.
    fn confirmed(
        &self,
        state: &mut State,
        reading: &Reading,
        remarks: Vec<Remark>,
        shell: &mut Shell,
    ) {
        let Some((now, true)) = reading.now(shell) else {
            return;
        };
        let level = self.level(&now);
        let mut remarks: Vec<_> = (remarks.into_iter())
            .filter(|remark| level.includes(remark.topic, remark.critical))
            .collect();
        if remarks.is_empty() {
            return self.found_nothing(&now, shell);
        }
        if !now.is_wanted {
            remarks.truncate(1);
        }
        for remark in remarks {
            if let Err(problem) = self.comment(&now, remark, shell) {
                return self.fail(state, &now, problem, shell);
            }
        }
    }

    /// Comments on a line of a function in the name of the model that confirmed the remark.
    fn comment(&self, reading: &Reading, remark: Remark, shell: &mut Shell) -> Result<(), String> {
        let (path, row) = (&reading.subject.path, reading.row_of(&remark.line));
        let comment = retrowork_comments::Remark {
            by: self
                .assistant
                .signature(Model::Confirming)
                .unwrap_or_default(),
            text: remark.text,
            critical: remark.critical,
            topic: Some(remark.topic),
            unasked: !reading.is_wanted,
        };
        self.comments
            .add_remark(path, &reading.text, row..row + 1, comment, shell)?;
        let by = self.assistant.name(Model::Confirming).unwrap_or_default();
        let file = file_name(path);
        let line = row + 1;
        if remark.critical {
            let news = format!("{by} commented on a critical mistake in {file}:{line}");
            shell.set_failure(news, ViewId::literal(VIEW_COMMENTS));
        } else if reading.is_wanted {
            shell.set_status(format!("{by} commented on {file}:{line}"));
        }
        Ok(())
    }

    /// Why the assistant does not comment by itself now, although the user wants that.
    fn notice(&self, shell: &Shell, state: &State) -> Option<String> {
        if !self.is_on() {
            return None;
        }
        if let Some(Pause { reason, .. }) = &state.pause {
            return Some(format!(
                "The assistant reads no functions for five minutes, or until you have it check \
                 one. {reason}"
            ));
        }
        let unread = self.comments.unread();
        if unread >= MAX_UNREAD {
            return Some(format!(
                "{} are unread. The assistant reads no more functions until you have looked at \
                 some.",
                counted(unread, "comment")
            ));
        }
        let path = edited(shell)?.1.path();
        let refused = self
            .may_see(&path)
            .and_then(|()| self.workspace.can_lint(&path));
        let reason = refused.err().filter(|_| !self.workspace.is_restoring())?;
        Some(format!(
            "The assistant does not comment by itself here: {reason}"
        ))
    }
}

/// What the questions about a function begin with.
fn asked<'a>(reading: &'a Reading, code: &'a str) -> overlooked::Asked<'a> {
    let name = &reading.subject.name;
    overlooked::Asked { name, code }
}

/// The name of the file at `path`, for the user.
fn file_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

/// What the tools report on `function`, each with its line, or `None` if they had another
/// version of it.
fn on(findings: &Findings, function: &Function) -> Option<Vec<String>> {
    let function = function.find_in(&findings.text)?;
    let text = Rope::from_str(&findings.text);
    let rows = rows(&text, &function);
    let mut found: Vec<_> = (findings.diagnostics.iter())
        .filter_map(|finding| {
            let row = finding.location.as_ref()?.line.checked_sub(1)?;
            (rows.contains(&row)).then(|| format!("`{}`: {}", line(&text, row), finding.message))
        })
        .collect();
    // Cargo reports it again for every target that shares the source.
    found.sort();
    found.dedup();
    Some(found)
}

impl DocumentObserver for Remarks {
    /// What is asked goes along with its file.
    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        let State { linting, asked, .. } = &mut *state;
        let readings = linting.iter_mut().map(|linting| &mut linting.reading);
        for reading in readings.chain(asked.iter_mut().map(|asked| &mut asked.reading)) {
            if let Some(path) = moved_path(&reading.subject.path, source, destination) {
                reading.subject.path = path;
            }
        }
    }

    /// What did not compile may compile now, and a function that the user wants read can be.
    fn document_saved(&self, path: &Path, cx: &mut CommandContext<'_>) {
        let shell = &mut *cx.shell;
        let mut state = self.state.borrow_mut();
        state.broken.clear();
        let is_it = |wanted: &mut (DocumentId, Key)| {
            session(shell, wanted.0).is_some_and(|session| session.path() == path)
        };
        if let Some((document, key)) = state.wanted.take_if(is_it)
            && let Some(session) = session(shell, document)
            && let (functions, _) = functions(&session.text().to_string())
            && let Some(function) = functions.into_iter().find(|it| it.key == key)
        {
            let reading = Reading::new(document, &session, function);
            self.read_now(&mut state, reading, shell);
        }
    }

    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        let shell = &mut *cx.shell;
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        if self.assistant.name(Model::Reading).is_none() {
            state.asked.clear();
        }
        self.give_up(state, shell);
        (state.files).retain(|document, _| shell.document(*document).is_some());
        if !self.is_on() {
            // What the user does until it is on again does not count.
            state.files.clear();
            state.caret = None;
            state.pause = None;
            state.linting.retain(|linting| linting.reading.is_wanted);
            state.asked.retain(|asked| asked.reading.is_wanted);
        } else if self.follow(shell, state) {
            self.ask_next(shell, state);
        }
        self.comments.set_notice(self.notice(shell, state));
    }
}
