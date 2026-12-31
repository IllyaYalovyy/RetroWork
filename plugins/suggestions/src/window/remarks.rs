//! Follows the functions that the user changes, and has a model tell what they
//! may have overlooked there.
//!
//! A function is asked about when the caret has left it, or when the file was
//! saved and it stays as it is. Only what the user typed counts: a function that
//! a rename, a formatter or another program changed is not asked about. What
//! the model calls critical is checked by a second question, for which it reads
//! the project, before the user gets to see it.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    mem,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use retrowork_assistant::{Answer, Assistant, Heard, Listener, STOPPED, Topic};
use retrowork_comments::{Comments, VIEW_COMMENTS};
use retrowork_editor::open_source;
use retrowork_platform::{
    Alarm, CommandContext, DocumentId, DocumentObserver, Severity, Shell, TextPoint, ViewId,
    document_file::moved_path,
    document_session::DocumentSession,
    host::Host,
    settings::{Setting, Settings},
};
use retrowork_projects::ProjectWorkspace;
use ropey::{LineType, Rope};

use crate::{
    VIEW_SUGGESTIONS,
    functions::Key,
    window::functions::{Function, functions},
    window::{
        SETTING_CRITICAL,
        code::lines_around,
        edited,
        needs::{LATE, LIMIT},
        overlooked::{self, Claimed, MODEL, Remark},
    },
};

/// How long the caret rests before the text is looked at.
const REST: Duration = Duration::from_millis(300);
/// How long the caret is elsewhere before a function counts as left.
const LEFT: Duration = Duration::from_secs(2);
/// How long a file stays as it was saved before its functions count as done,
/// although the caret is still there.
const DONE: Duration = Duration::from_secs(5);
/// How long no function is asked about after a question had no answer, unless
/// the user wants it.
const PAUSE: Duration = Duration::from_secs(300);
/// How many questions there are at the same time.
const MAX_ASKED: usize = 2;
/// The most remarks that are kept.
const MAX_REMARKS: usize = 50;
/// How many remarks on one function a question tells the model not to repeat.
const MAX_KNOWN: usize = 10;
/// Smaller functions, in words and signs, leave nothing to overlook.
const MIN_SIZE: usize = 15;
/// Larger functions, in bytes, are asked about only if the user wants it.
const MAX_SIZE: usize = 32 * 1024;

const NO_FUNCTION: &str = "Put the caret in a function of a Rust file first";

/// An open file whose functions are followed.
struct File {
    path: PathBuf,
    /// The state of the text that the functions are from.
    revision: u64,
    functions: Vec<Function>,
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
    /// Whether the file on disk is older.
    is_unsaved: bool,
}

/// A question that a model works on.
struct Asked {
    number: u64,
    reading: Reading,
    /// The remark that is checked, if that is what the question is about.
    claim: Option<Remark>,
    since: Instant,
    /// Withdraws the question when it is dropped.
    listener: Listener,
}

/// A remark that the user has not settled yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Open {
    /// Names it in the links of the pane.
    pub(crate) number: u64,
    subject: Subject,
    pub(crate) remark: Remark,
    /// The rows of the function's name and of the line, as far as they were
    /// followed.
    start: usize,
    row: usize,
}

impl Open {
    /// The names of the function and of its file, and the number of the line.
    pub(crate) fn place(&self) -> (&str, String, usize) {
        let file = self.subject.path.file_name().unwrap_or_default();
        let file = file.to_string_lossy().into_owned();
        (&self.subject.name, file, self.row + 1)
    }
}

#[derive(Default)]
struct State {
    files: BTreeMap<DocumentId, File>,
    caret: Option<Caret>,
    asked: Vec<Asked>,
    /// The newest first.
    open: Vec<Open>,
    /// Remarks that the user does not want to hear again.
    settled: BTreeMap<Subject, Vec<String>>,
    /// Numbers the questions and the remarks.
    serial: u64,
    /// What came of the last question.
    outcome: Option<Outcome>,
}

/// What came of a question.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    /// How many remarks there are on the function of this name.
    Remarks(String, usize),
    /// A critical mistake in the function of this name became a comment.
    Commented(String),
    /// Why there was no answer about the function of this name, and when that
    /// was.
    Failed(String, String, Instant),
    /// The user stopped the check of a critical remark on the function of this
    /// name, and when that was. The remark is listed without it.
    Unchecked(String, Instant),
}

/// What the pane tells about the remarks.
pub(crate) struct Shown {
    /// Who makes them. `None` as long as nobody is chosen.
    pub(crate) by: Option<String>,
    pub(crate) open: Vec<Open>,
    /// The names of the functions that are read now.
    pub(crate) read: Vec<String>,
    pub(crate) outcome: Option<Outcome>,
    /// The name of the function at the caret, if it can be asked about now.
    pub(crate) here: Option<String>,
    /// Whether critical remarks become comments.
    pub(crate) comments: bool,
}

/// Has a model look at the functions that the user changed.
pub(crate) struct Remarks {
    assistant: Rc<Assistant>,
    comments: Rc<Comments>,
    workspace: Rc<ProjectWorkspace>,
    settings: Rc<Settings>,
    /// Whether critical remarks become comments, also while the pane is hidden.
    critical: Setting<bool>,
    /// Where the files of the projects are.
    host: Host,
    alarm: Alarm,
    state: RefCell<State>,
}

/// The services that [`Remarks`] uses.
pub(crate) struct Services {
    pub(crate) assistant: Rc<Assistant>,
    pub(crate) comments: Rc<Comments>,
    pub(crate) workspace: Rc<ProjectWorkspace>,
    pub(crate) settings: Rc<Settings>,
}

impl File {
    /// A file whose functions are as the user found them.
    fn new(session: &DocumentSession) -> Self {
        let mut file = Self {
            path: session.path(),
            revision: session.revision(),
            functions: functions(&session.text().to_string()).0,
            known: HashMap::new(),
            edited: HashMap::new(),
            saved: None,
        };
        let digests = file.functions.iter().map(|it| (it.key.clone(), it.digest));
        file.known = digests.collect();
        file
    }

    /// Takes in the text as it is now, which the user changed at the byte
    /// `typed`. Returns the functions that something else changed, or `None` if
    /// the text is no Rust, so that some can be missing.
    fn follow(&mut self, session: &DocumentSession, typed: usize) -> Option<Vec<Key>> {
        let (functions, is_rust) = functions(&session.text().to_string());
        let before: HashMap<_, _> = (self.functions.iter())
            .map(|function| (&function.key, function.digest))
            .collect();
        let mut others = Vec::new();
        for function in &functions {
            let Function { key, digest, .. } = function;
            if self.known.get(key) == Some(digest) {
                self.edited.remove(key);
            } else if before.get(key) == Some(digest) {
                // It was changed earlier.
            } else if function.has(typed) {
                self.edited.insert(key.clone(), None);
            } else if !self.edited.contains_key(key) {
                self.known.insert(key.clone(), *digest);
                others.push(key.clone());
            }
        }
        self.functions = functions;
        self.revision = session.revision();
        is_rust.then_some(others)
    }

    fn function(&self, key: &Key) -> Option<&Function> {
        self.functions.iter().find(|function| function.key == *key)
    }
}

/// The row of a byte of `text`.
fn row(text: &Rope, byte: usize) -> usize {
    text.byte_to_line_idx(byte, LineType::LF)
}

/// The row of `function` in `text` that reads like `line`: the one next to the
/// row `near` if there are several.
fn row_of(text: &Rope, function: &Function, line: &str, near: usize) -> Option<usize> {
    let line = line.lines().map(str::trim).find(|line| !line.is_empty())?;
    (row(text, function.range.start)..=row(text, function.range.end))
        .filter(|row| text.line(*row, LineType::LF).to_string().trim() == line)
        .min_by_key(|row| row.abs_diff(near))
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
            is_unsaved: session.status().dirty,
        }
    }

    /// The function with the lines around it.
    fn code(&self) -> String {
        lines_around(&self.text.to_string(), self.function.range.clone())
    }

    /// The rows of the function's name and of a remark on this `line`, if the
    /// function has it.
    fn rows(&self, line: &str) -> (usize, Option<usize>) {
        let start = row(&self.text, self.function.start);
        (start, row_of(&self.text, &self.function, line, start))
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
        Some((Self::new(self.document, &session, function), is_same))
    }
}

/// Follows the line of a remark into another `text` of its file. Returns whether
/// the remark still counts: not if the function is gone, or if something else
/// than the user changed it and the line.
fn follow_remark(open: &mut Open, file: &File, others: Option<&[Key]>, text: &Rope) -> bool {
    let key = &open.subject.key;
    let Some(function) = file.function(key) else {
        return others.is_none();
    };
    let start = row(text, function.start);
    let near = (open.row + start).saturating_sub(open.start);
    let last = row(text, function.range.end);
    let found = row_of(text, function, &open.remark.line, near);
    (open.start, open.row) = (start, found.unwrap_or(near.min(last)));
    found.is_some() || others.is_none_or(|others| !others.contains(key))
}

/// Follows the remarks on `file` into its `text`, and forgets those that do not
/// count any more.
fn follow_remarks(open: &mut Vec<Open>, file: &File, others: Option<&[Key]>, text: &Rope) {
    open.retain_mut(|open| {
        open.subject.path != file.path || follow_remark(open, file, others, text)
    });
}

/// Whether a compiler complains about a line of `function`.
fn has_errors(session: &DocumentSession, function: &Function) -> bool {
    let text = session.text();
    let lines = row(&text, function.range.start) + 1..=row(&text, function.range.end) + 1;
    session.diagnostics().iter().any(|diagnostic| {
        diagnostic.severity == Severity::Error && lines.contains(&diagnostic.start.line)
    })
}

/// Whether the user is told unasked what they may have overlooked in `function`.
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
    /// The name of the function at the caret.
    fn here(&self) -> Option<&str> {
        let caret = self.caret.as_ref()?;
        let file =
            (self.files.get(&caret.document)).filter(|file| file.revision == caret.revision)?;
        let mut functions = file.functions.iter();
        let function = functions.find(|function| function.has(caret.offset))?;
        Some(&function.name)
    }

    /// Lists a remark at the place `index`.
    fn add(&mut self, index: usize, reading: &Reading, remark: Remark) {
        self.serial += 1;
        let (start, row) = reading.rows(&remark.line);
        let open = Open {
            number: self.serial,
            subject: reading.subject.clone(),
            remark,
            start,
            row: row.unwrap_or(start),
        };
        self.open.insert(index.min(self.open.len()), open);
        self.open.truncate(MAX_REMARKS);
        let count = |open: &&Open| open.subject == reading.subject;
        let count = self.open.iter().filter(count).count();
        self.outcome = Some(Outcome::Remarks(reading.subject.name.clone(), count));
    }

    /// Notes that a remark is not wanted again.
    fn settle(&mut self, subject: Subject, text: String) {
        let settled = self.settled.entry(subject).or_default();
        if settled.len() == MAX_KNOWN {
            settled.remove(0);
        }
        settled.push(text);
    }

    /// Notes why a question about a function has no answer. It will be asked
    /// again.
    fn fail(&mut self, reading: &Reading, problem: String) {
        let now = Instant::now();
        let name = reading.subject.name.clone();
        self.outcome = Some(Outcome::Failed(name, problem, now));
        let Function { key, digest, .. } = &reading.function;
        if let Some(file) = self.files.get_mut(&reading.document)
            && file.known.get(key) == Some(digest)
        {
            file.known.remove(key);
            file.edited.insert(key.clone(), Some(now));
        }
    }

    /// Stops waiting for answers that take too long.
    fn give_up(&mut self) {
        let is_late = |asked: &mut Asked| asked.since.elapsed() >= LIMIT;
        let late: Vec<_> = self.asked.extract_if(.., is_late).collect();
        for asked in late {
            let Asked {
                reading,
                claim,
                listener,
                ..
            } = asked;
            listener.give_up(LATE);
            match claim {
                Some(claim) => self.add(0, &reading, unchecked(claim)),
                None => self.fail(&reading, LATE.into()),
            }
        }
    }
}

/// A critical remark that could not be checked is as good as any other.
fn unchecked(claim: Remark) -> Remark {
    Remark {
        critical: false,
        ..claim
    }
}

impl Remarks {
    pub(crate) fn new(services: Services, critical: Setting<bool>, host: Host) -> Self {
        let Services {
            assistant,
            comments,
            workspace,
            settings,
        } = services;
        Self {
            assistant,
            comments,
            workspace,
            settings,
            critical,
            alarm: crate::window::alarm(&host),
            host,
            state: RefCell::default(),
        }
    }

    /// Whether critical remarks become comments.
    pub(crate) fn comments_on_critical(&self) -> bool {
        self.critical.get()
    }

    /// Lets critical remarks become comments, or not any more.
    pub(crate) fn switch_critical(&self, shell: &mut Shell) -> Result<(), String> {
        let on = !self.critical.get();
        self.settings.set_user(SETTING_CRITICAL, &on, shell)
    }

    /// Why critical mistakes cannot be looked for.
    pub(crate) fn can_look(&self) -> Result<(), String> {
        match self.assistant.name(MODEL) {
            Some(_) => Ok(()),
            None => Err("Choose an assistant in the settings first".into()),
        }
    }

    pub(crate) fn shown(&self) -> Shown {
        let state = self.state.borrow();
        let read: Vec<_> = (state.asked.iter())
            .map(|asked| asked.reading.subject.name.clone())
            .collect();
        let here = state
            .here()
            .filter(|name| !read.iter().any(|it| it == name));
        Shown {
            by: self.assistant.signature(MODEL),
            open: state.open.clone(),
            here: here.map(str::to_owned),
            read,
            // Remarks that are all gone leave nothing to tell of them.
            outcome: (state.outcome.clone()).filter(|outcome| match outcome {
                Outcome::Remarks(name, 1..) => {
                    state.open.iter().any(|open| open.subject.name == *name)
                }
                _ => true,
            }),
            comments: self.comments_on_critical(),
        }
    }

    /// Why no function can be looked at.
    pub(crate) fn can_check(&self, shell: &Shell) -> Result<(), String> {
        self.can_look()?;
        edited(shell).map(|_| ()).ok_or_else(|| NO_FUNCTION.into())
    }

    /// Has the model look at the function at the caret now.
    pub(crate) fn check_here(&self, shell: &Shell) -> Result<(), String> {
        let reading = here(shell).ok_or(NO_FUNCTION)?;
        self.may_see(&reading.subject.path)?;
        self.ask(&mut self.state.borrow_mut(), reading);
        Ok(())
    }

    /// Asks about functions again after there was no answer.
    pub(crate) fn go_on(&self) {
        self.state.borrow_mut().outcome = None;
    }

    /// Goes to the line of a remark.
    pub(crate) fn go_to(&self, number: u64, shell: &mut Shell) {
        let state = self.state.borrow();
        if let Some(open) = state.open.iter().find(|open| open.number == number) {
            open_source(shell, &open.subject.path, TextPoint::new(open.row + 1, 1));
        }
    }

    /// Puts a remark away. The model is told not to make it again.
    pub(crate) fn dismiss(&self, number: u64) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        if let Some(index) = state.open.iter().position(|open| open.number == number) {
            let open = state.open.remove(index);
            state.settle(open.subject, open.remark.text);
        }
    }

    /// Makes a comment of a remark, which stays with the code.
    pub(crate) fn keep(&self, number: u64, shell: &mut Shell) -> Result<(), String> {
        let open = {
            let state = self.state.borrow();
            let open = state.open.iter().find(|open| open.number == number);
            open.cloned().ok_or("The remark is gone")?
        };
        self.comment(&open.subject.path, open.row, &open.remark, shell)?;
        self.dismiss(number);
        shell.set_status("The remark is a comment now");
        Ok(())
    }

    /// Comments on the `row` of the file at `path`, in the name of the model.
    fn comment(
        &self,
        path: &Path,
        row: usize,
        remark: &Remark,
        shell: &Shell,
    ) -> Result<(), String> {
        let comment = retrowork_comments::Remark {
            by: self.assistant.signature(MODEL).unwrap_or_default(),
            text: remark.text.clone(),
            critical: remark.critical,
            topic: Some(retrowork_comments::Topic::Mistake),
        };
        self.comments.add_remark(path, row..row + 1, comment, shell)
    }

    fn may_see(&self, path: &Path) -> Result<(), String> {
        crate::window::may_see(&self.assistant, &self.workspace, path)
    }

    /// Whether changed functions are asked about.
    fn is_on(&self, shell: &Shell) -> bool {
        self.assistant.name(MODEL).is_some()
            && (shell.is_view_shown(VIEW_SUGGESTIONS) || self.comments_on_critical())
    }

    /// Takes in what the user changed. Returns whether the caret rests, so that
    /// all is known.
    fn follow(&self, shell: &Shell, state: &mut State) -> bool {
        let State {
            files, caret, open, ..
        } = state;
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
            let file = (files.entry(*document)).or_insert_with(|| {
                let file = File::new(session);
                // The text can have changed while the pane was hidden.
                follow_remarks(open, &file, None, &session.text());
                file
            });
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
                let others = file.follow(session, typed);
                follow_remarks(open, file, others.as_deref(), &session.text());
            }
        } else {
            *caret = None;
        }
        for (document, file) in files {
            if file.edited.is_empty() {
                continue;
            }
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

    /// Asks about the functions that the user has left, the first one first.
    fn ask_next(&self, shell: &Shell, state: &mut State) {
        let now = Instant::now();
        if let Some(Outcome::Failed(_, _, when) | Outcome::Unchecked(_, when)) = &state.outcome {
            let left = PAUSE.saturating_sub(when.elapsed());
            if !left.is_zero() {
                return self.alarm.set(left);
            }
            state.outcome = None;
        }
        let mut due = Vec::new();
        let mut next: Option<Instant> = None;
        let open = (state.files.iter())
            .filter(|(_, file)| !file.edited.is_empty() && self.may_see(&file.path).is_ok())
            .filter_map(|(document, file)| Some((document, file, session(shell, *document)?)))
            .filter(|(_, file, session)| session.revision() == file.revision);
        for (document, file, session) in open {
            for function in file.functions.iter().filter(|it| is_worth_it(it)) {
                let Some(left) = file.edited.get(&function.key) else {
                    continue;
                };
                let left = left.map(|left| left + LEFT);
                let done = file.saved.map(|saved| saved + DONE);
                let Some(when) = left.into_iter().chain(done).min() else {
                    continue;
                };
                if when > now {
                    next = Some(next.map_or(when, |next| next.min(when)));
                } else if !has_errors(&session, function) {
                    due.push((when, Reading::new(*document, &session, function.clone())));
                }
            }
        }
        due.sort_by_key(|(when, _)| *when);
        let free = MAX_ASKED.saturating_sub(state.asked.len());
        for (_, reading) in due.into_iter().take(free) {
            self.ask(state, reading);
        }
        if let Some(next) = next {
            self.alarm.set(next - now);
        }
    }

    /// Asks what the user overlooked in a function. What goes wrong is said in
    /// the pane.
    fn ask(&self, state: &mut State, reading: Reading) {
        let Reading {
            document,
            subject,
            function,
            text,
            ..
        } = &reading;
        let rows = row(text, function.range.start)..row(text, function.range.end) + 1;
        let mut known = state.settled.get(subject).cloned().unwrap_or_default();
        let comments = self.comments.remarks_on(&subject.path, &rows);
        known.extend(comments);
        known.sort();
        known.dedup();
        let question = overlooked::question(&function.name, &reading.code(), &known);
        if let Some(file) = state.files.get_mut(document) {
            file.known.insert(function.key.clone(), function.digest);
            file.edited.remove(&function.key);
        }
        // An earlier question about it is of no use any more.
        (state.asked).retain(|asked| asked.reading.subject != reading.subject);
        if let Err(problem) = self.put(state, &overlooked::overlooked(), &question, &reading, None)
        {
            state.fail(&reading, problem);
        }
    }

    /// Has the model look for reasons why a critical remark is wrong.
    fn check(&self, state: &mut State, reading: &Reading, claim: Remark) {
        let Subject { path, name, .. } = &reading.subject;
        let root = self.workspace.root_of(path);
        let folder = root.or_else(|| Some(path.parent()?.to_owned()));
        let folder = folder.unwrap_or_default();
        let file = path.strip_prefix(&folder).unwrap_or(path).display();
        let claimed = Claimed {
            name,
            file: &file.to_string(),
            is_unsaved: reading.is_unsaved,
            code: &reading.code(),
        };
        let question = overlooked::claim(&claimed, &claim);
        let topic = overlooked::check(folder);
        if (self.put(state, &topic, &question, reading, Some(claim.clone()))).is_err() {
            state.add(0, reading, unchecked(claim));
        }
    }

    /// Puts a question to the model. [`Self::answered`] gets the answer.
    fn put(
        &self,
        state: &mut State,
        topic: &Topic,
        question: &str,
        reading: &Reading,
        claim: Option<Remark>,
    ) -> Result<(), String> {
        state.serial += 1;
        let number = state.serial;
        let mut listener = self.assistant.listen(topic, &self.host)?;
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
        self.alarm.set(LIMIT);
        state.asked.push(Asked {
            number,
            reading: reading.clone(),
            claim,
            since: Instant::now(),
            listener,
        });
        Ok(())
    }

    /// Says that the user stopped a question. The function is not asked about again until
    /// it changes or the user wants that.
    fn stopped(&self, number: u64) {
        let mut state = self.state.borrow_mut();
        let asked = state.asked.extract_if(.., |asked| asked.number == number);
        for Asked { reading, claim, .. } in asked.collect::<Vec<_>>() {
            let now = Instant::now();
            let is_check = claim.is_some();
            if let Some(claim) = claim {
                state.add(0, &reading, unchecked(claim));
            }
            let name = reading.subject.name;
            state.outcome = Some(if is_check {
                Outcome::Unchecked(name, now)
            } else {
                Outcome::Failed(name, STOPPED.into(), now)
            });
        }
    }

    /// Takes the answer to a question, unless the question was withdrawn.
    fn answered(&self, number: u64, answer: Result<Answer, String>, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some(index) = state.asked.iter().position(|asked| asked.number == number) else {
            return;
        };
        let Asked { reading, claim, .. } = state.asked.remove(index);
        let Some(claim) = claim else {
            return match answer.and_then(overlooked::remarks) {
                Ok(remarks) => self.told(state, &reading, remarks, shell),
                Err(problem) => state.fail(&reading, problem),
            };
        };
        match answer.and_then(overlooked::confirmed) {
            Ok(Some(text)) => self.confirmed(state, &reading, Remark { text, ..claim }, shell),
            Ok(None) => {}
            Err(_) => state.add(0, &reading, unchecked(claim)),
        }
    }

    /// Lists what the model said about a function, in the place of what it said
    /// before. What is critical is checked first.
    fn told(&self, state: &mut State, reading: &Reading, remarks: Vec<Remark>, shell: &Shell) {
        state.open.retain(|open| open.subject != reading.subject);
        let now = reading.now(shell);
        // Remarks on a function that was changed or removed since may all be
        // dropped, so that nothing can be said about what was found.
        let is_known = remarks.is_empty() || now.as_ref().is_some_and(|(_, is_same)| *is_same);
        state.outcome = is_known.then(|| Outcome::Remarks(reading.subject.name.clone(), 0));
        let Some((now, is_same)) = now else {
            return;
        };
        // A function that was changed since is asked about once more. Until then,
        // what is said about lines that it still has is of use.
        let mut index = 0;
        for remark in remarks {
            if remark.critical && is_same {
                self.check(state, &now, remark);
            } else if is_same || now.rows(&remark.line).1.is_some() {
                state.add(index, &now, unchecked(remark));
                index += 1;
            }
        }
    }

    /// Tells the user of a critical mistake: with a comment if they want that,
    /// and else in the pane.
    fn confirmed(&self, state: &mut State, reading: &Reading, remark: Remark, shell: &mut Shell) {
        let Some((reading, true)) = reading.now(shell) else {
            return;
        };
        let path = &reading.subject.path;
        let (start, row) = reading.rows(&remark.line);
        let row = row.unwrap_or(start);
        if self.comments_on_critical() && self.comment(path, row, &remark, shell).is_ok() {
            let by = self.assistant.name(MODEL).unwrap_or_default();
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            let line = row + 1;
            let news = format!("{by} commented on a critical mistake in {file}:{line}");
            shell.set_failure(news, ViewId::literal(VIEW_COMMENTS));
            state.outcome = Some(Outcome::Commented(reading.subject.name.clone()));
            state.settle(reading.subject, remark.text);
        } else {
            state.add(0, &reading, remark);
        }
    }
}

impl DocumentObserver for Remarks {
    /// Remarks go along with their file.
    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        let follow = |subject: &mut Subject| {
            if let Some(path) = moved_path(&subject.path, source, destination) {
                subject.path = path;
            }
        };
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        (state.open.iter_mut()).for_each(|open| follow(&mut open.subject));
        (state.asked.iter_mut()).for_each(|asked| follow(&mut asked.reading.subject));
        let settled = mem::take(&mut state.settled).into_iter();
        state.settled = settled
            .map(|(mut subject, remarks)| {
                follow(&mut subject);
                (subject, remarks)
            })
            .collect();
    }

    fn documents_changed(&self, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        if self.assistant.name(MODEL).is_none() {
            state.asked.clear();
        }
        state.give_up();
        (state.files).retain(|document, _| shell.document(*document).is_some());
        if !self.is_on(shell) {
            // What the user does until it is on again does not count.
            state.files.clear();
            state.caret = None;
        } else if self.follow(shell, state) {
            self.ask_next(shell, state);
        }
    }
}
