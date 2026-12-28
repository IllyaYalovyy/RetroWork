//! The tests that a model writes for one function: how they get there and how
//! they get into the file.

use std::{
    cell::RefCell,
    fs, mem,
    path::{Path, PathBuf},
    rc::Rc,
    thread::{self, JoinHandle},
};

use retrowork_assistant::{Answer, Assistant, Heard, Listener};
use retrowork_editor::open_source_file;
use retrowork_host::work::Cancellation;
use retrowork_platform::{
    DocumentId, DocumentObserver, Inbox, ModuleResource, Shell, ShutdownWorker, ViewId,
    document_session::DocumentSession,
};
use retrowork_projects::ProjectWorkspace;
use ropey::Rope;

use crate::{
    VIEW_TESTS,
    ask::{self, Proposed, Subject, Tests},
    test_code::{self, Place},
    trying::{Found, Job, Tried},
};

/// A test that was written.
pub(crate) struct Test {
    pub(crate) proposed: Proposed,
    pub(crate) found: Found,
    pub(crate) is_inserted: bool,
}

/// How far the work is.
pub(crate) enum Step {
    /// Nobody was asked yet, because the user has not chosen who answers.
    Unasked,
    /// A model works. Dropping the listener withdraws the question.
    Asked {
        doing: String,
        _listener: Listener,
    },
    /// The tests in the answer run.
    Running {
        tests: Tests,
        _stop: Stop,
    },
    /// Why there are no tests, or why none could run.
    Failed(String),
    Done,
}

/// Stops the tests when it is dropped.
pub(crate) struct Stop(Cancellation);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// The work on the tests for one function.
pub(crate) struct Work {
    number: u64,
    pub(crate) subject: Subject,
    /// The project folder, the file that the tests go into, and their place there.
    root: PathBuf,
    home: PathBuf,
    place: Place,
    /// Who writes the tests, and what the answer cost in US dollars.
    pub(crate) by: String,
    pub(crate) price: Option<f64>,
    pub(crate) step: Step,
    imports: Vec<String>,
    /// The tests that were tried.
    pub(crate) tests: Vec<Test>,
    pub(crate) selected: usize,
    /// The rows of tests that go into the file once it is open.
    waiting: Vec<usize>,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) work: Option<Work>,
    /// How often a model was asked.
    count: u64,
}

/// Has tests written, tries them, and puts them into the file.
pub(crate) struct Writer {
    pub(crate) assistant: Rc<Assistant>,
    workspace: Rc<ProjectWorkspace>,
    inbox: Inbox,
    pub(crate) state: RefCell<State>,
    /// Runs the tests of the last answer.
    thread: RefCell<Option<JoinHandle<()>>>,
}

impl Writer {
    pub(crate) fn new(
        assistant: Rc<Assistant>,
        workspace: Rc<ProjectWorkspace>,
        inbox: Inbox,
    ) -> Self {
        Self {
            assistant,
            workspace,
            inbox,
            state: RefCell::default(),
            thread: RefCell::default(),
        }
    }

    /// The Rust file that the user edits, with its project folder.
    fn edited(&self, shell: &Shell) -> Result<(DocumentSession, PathBuf), String> {
        let session = (shell.active_document())
            .and_then(|document| document.provider.session())
            .filter(|session| (session.path().extension()).is_some_and(|name| name == "rs"))
            .ok_or("Open a Rust file first")?;
        let root = self.workspace.root_of(&session.path());
        Ok((session, root.ok_or("The file is in no open project")?))
    }

    pub(crate) fn can_write(&self, shell: &Shell) -> Result<(), String> {
        self.edited(shell).map(drop)
    }

    /// Has tests written for the function at the caret, and shows the view.
    pub(crate) fn write(&self, shell: &mut Shell) -> Result<(), String> {
        const NO_FUNCTION: &str = "Put the caret in a function that is not a test";
        let (session, root) = self.edited(shell)?;
        let caret = session.selection().ok_or(NO_FUNCTION)?.end;
        let text = session.text().to_string();
        let function = test_code::function_at(&text, caret).ok_or(NO_FUNCTION)?;
        let file = session.path();
        let home = test_code::tests_file(&file, &text);
        let place = match home {
            Some(_) => Place::File,
            None => Place::Braces,
        };
        let home = home.unwrap_or_else(|| file.clone());
        if !home.starts_with(&root) {
            return Err("The tests of this file are outside of the project".into());
        }
        let subject = Subject {
            name: function.name,
            path: below(&root, &file).display().to_string(),
            first_line: text[..function.range.start].matches('\n').count() + 1,
            code: text[function.range].to_owned(),
            imports: test_code::imports(&text_of(&home, shell)?, place),
            unsaved: session.status().dirty.then_some(text),
        };
        self.state.borrow_mut().work = Some(Work {
            number: 0,
            subject,
            root,
            home,
            place,
            by: String::new(),
            price: None,
            step: Step::Unasked,
            imports: Vec::new(),
            tests: Vec::new(),
            selected: 0,
            waiting: Vec::new(),
        });
        shell.show_view(ViewId::literal(VIEW_TESTS));
        self.ask();
        Ok(())
    }

    /// Asks a model for the tests, once the user has chosen one.
    pub(crate) fn ask(&self) {
        let State { work, count } = &mut *self.state.borrow_mut();
        let (Some(work), Some(by)) = (work, self.assistant.signature(ask::MODEL)) else {
            return;
        };
        *count += 1;
        let number = *count;
        let listener = (self.assistant.may_see(&work.subject.path))
            .and_then(|()| {
                (self.assistant).listen(&ask::topic(work.root.clone()), self.inbox.clone())
            })
            .and_then(|mut listener| {
                listener.ask(&ask::question(&work.subject), move |heard, cx| {
                    if let Some(writer) = cx.services.get::<Self>() {
                        writer.hear(number, heard, cx.shell);
                    }
                })?;
                Ok(listener)
            });
        work.step = match listener {
            Ok(listener) => Step::Asked {
                doing: "reads the code".into(),
                _listener: listener,
            },
            Err(problem) => Step::Failed(problem),
        };
        (work.number, work.by, work.price) = (number, by, None);
        work.tests.clear();
        work.selected = 0;
    }

    /// Takes what the model does, and its tests.
    fn hear(&self, number: u64, heard: Heard, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let Some(work) = state.work.as_mut().filter(|work| work.number == number) else {
            return;
        };
        let now = match heard {
            Heard::Reads(file) => {
                format!("reads {}", below(&work.root, Path::new(&file)).display())
            }
            Heard::Searches(text) => format!("looks for “{text}”"),
            Heard::Answer(answer) => {
                let tried = answer.and_then(|answer| self.try_out(work, answer, shell));
                work.step = tried.unwrap_or_else(Step::Failed);
                return;
            }
        };
        if let Step::Asked { doing, .. } = &mut work.step {
            *doing = now;
        }
    }

    /// Runs the tests in `answer` on a thread, with the texts that the editors
    /// have.
    fn try_out(&self, work: &mut Work, answer: Answer, shell: &Shell) -> Result<Step, String> {
        work.price = answer.price;
        let tests = ask::tests(answer)?;
        let unsaved = (shell.documents().iter())
            .filter_map(|open| open.provider.session())
            .filter(|session| session.status().dirty && session.path() != work.home)
            .filter(|session| session.path().starts_with(&work.root))
            .map(|session| {
                let path = below(&work.root, &session.path()).to_owned();
                (path, session.text().to_string())
            });
        let codes: Vec<_> = (tests.tests.iter()).map(|test| test.code.clone()).collect();
        let names: Vec<_> = (codes.iter())
            .flat_map(|code| test_code::test_names(&test_code::for_trial(code)))
            .collect();
        let job = Job {
            plan: self.workspace.test_plan(&work.home, &names)?,
            space: self.workspace.trial_space(),
            root: work.root.clone(),
            path: below(&work.root, &work.home).to_owned(),
            text: text_of(&work.home, shell)?,
            place: work.place,
            unsaved: unsaved.collect(),
            imports: tests.imports.clone(),
            tests: codes,
        };
        let (stop, number, inbox) = (Cancellation::default(), work.number, self.inbox.clone());
        let stopped = stop.clone();
        let thread = thread::Builder::new()
            .name("test-writer".into())
            .spawn(move || {
                let tried = job.run(&stopped);
                // Without a window there is nobody to tell.
                let _ = inbox.post_blocking(Box::new(move |cx| {
                    if let Some(writer) = cx.services.get::<Self>() {
                        writer.tried(number, tried);
                    }
                }));
            })
            .map_err(|error| format!("Cannot start a thread: {error}"))?;
        self.thread.replace(Some(thread));
        Ok(Step::Running {
            tests,
            _stop: Stop(stop),
        })
    }

    /// Takes what running the tests showed. Those that could not run come last.
    fn tried(&self, number: u64, tried: Result<Tried, String>) {
        let mut state = self.state.borrow_mut();
        let Some(work) = state.work.as_mut().filter(|work| work.number == number) else {
            return;
        };
        let Step::Running { tests, .. } = &mut work.step else {
            return;
        };
        match tried {
            Ok(Tried { found, imports }) => {
                work.tests = (mem::take(&mut tests.tests).into_iter().zip(found))
                    .map(|(proposed, found)| Test {
                        proposed,
                        found,
                        is_inserted: false,
                    })
                    .collect();
                (work.tests).sort_by_key(|test| matches!(test.found, Found::Unusable(_)));
                (work.imports, work.step) = (imports, Step::Done);
            }
            Err(problem) => work.step = Step::Failed(problem),
        }
    }

    /// Ends the work on the tests that are not there yet.
    pub(crate) fn stop(&self) {
        if let Some(work) = &mut self.state.borrow_mut().work {
            work.step = Step::Failed("You stopped this".into());
        }
    }

    /// Adds the tests in `rows` to their file as one edit, and brings the first
    /// of them into view. The next one is selected then. The file is opened
    /// first if it is not.
    pub(crate) fn insert(&self, rows: &[usize], shell: &mut Shell) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        let work = state.work.as_mut().ok_or("There are no tests")?;
        let Some((document, session)) = opened(&work.home, shell) else {
            work.waiting = rows.to_vec();
            open_source_file(shell, &work.home);
            return Ok(());
        };
        let code = |row: &usize| Some(work.tests.get(*row)?.proposed.code.as_str());
        let chosen: Vec<_> = rows.iter().filter_map(code).collect();
        if chosen.is_empty() {
            return Err("There is no test to insert".into());
        }
        let all: Vec<_> = (0..work.tests.len()).filter_map(|row| code(&row)).collect();
        let imports = test_code::needed(&work.imports, &all, &chosen);
        let added = test_code::add(&session.text().to_string(), work.place, &imports, &chosen)?;
        let start = added.ranges[0].start;
        let text = Rope::from_str(&added.text);
        session.replace_selecting(session.revision(), text, start..start)?;
        for row in rows {
            work.tests[*row].is_inserted = true;
        }
        let next = work.tests.iter().position(|test| !test.is_inserted);
        work.selected = next.unwrap_or(work.selected);
        shell.activate_open_document(document);
        Ok(())
    }
}

/// The path of `file` from the folder `root`, or all of it if it is elsewhere.
fn below<'a>(root: &Path, file: &'a Path) -> &'a Path {
    file.strip_prefix(root).unwrap_or(file)
}

/// The document with `file`, if it is open and loaded.
fn opened(file: &Path, shell: &Shell) -> Option<(DocumentId, DocumentSession)> {
    (shell.documents().iter())
        .filter_map(|open| Some((open.id, open.provider.session()?)))
        .find(|(_, session)| session.path() == file)
}

/// The text of `file` in its editor, or else on disk.
fn text_of(file: &Path, shell: &Shell) -> Result<String, String> {
    match opened(file, shell) {
        Some((_, session)) => Ok(session.text().to_string()),
        None => fs::read_to_string(file)
            .map_err(|error| format!("Cannot read {}: {error}", file.display())),
    }
}

impl ModuleResource for Writer {
    /// Stops the tests that run.
    fn shutdown(&self) {
        self.state.borrow_mut().work = None;
    }

    /// The program ends once their folder is deleted.
    fn begin_shutdown(&self) -> Option<ShutdownWorker> {
        self.shutdown();
        self.thread.take().map(ShutdownWorker::from)
    }
}

impl DocumentObserver for Writer {
    /// Goes on once the user has chosen who answers, and once the file that
    /// tests go into is open.
    fn documents_changed(&self, shell: &Shell) {
        let is_unasked = |work: &Work| matches!(work.step, Step::Unasked);
        let waits = self.state.borrow().work.as_ref().is_some_and(is_unasked);
        if waits && self.assistant.name(ask::MODEL).is_some() {
            self.ask();
        }
        let rows = match &mut self.state.borrow_mut().work {
            Some(work) if !work.waiting.is_empty() && opened(&work.home, shell).is_some() => {
                mem::take(&mut work.waiting)
            }
            _ => return,
        };
        // A full queue refuses it. Then the user can insert them again.
        let _ = self.inbox.try_post(Box::new(move |cx| {
            if let Some(writer) = cx.services.get::<Self>()
                && let Err(problem) = writer.insert(&rows, cx.shell)
            {
                cx.shell.report_failure(problem);
            }
        }));
    }
}
