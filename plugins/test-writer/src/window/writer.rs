//! The tests that a model writes for one function: how they get there and how
//! they get into the file.

use std::{
    cell::RefCell,
    mem,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_assistant::{Answer, Assistant, Heard, Listener, STOPPED};
use retrowork_editor::open_source_file;
use retrowork_platform::{
    DocumentId, DocumentObserver, Inbox, ModuleResource, Shell, ViewId,
    document_session::DocumentSession,
    host::{Host, Running},
};
use retrowork_projects::ProjectWorkspace;
use ropey::Rope;

use crate::{
    VIEW_TESTS,
    home::{FindHome, Home},
    test_code,
    trying::{Found, Tried, TryTests},
    window::ask::{self, Proposed, Subject, Tests},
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
    /// The tests in the answer run, until this is dropped.
    Running {
        tests: Tests,
        _running: Running,
    },
    /// Why there are no tests, or why none could run.
    Failed(String),
    Done,
}

/// The work on the tests for one function.
pub(crate) struct Work {
    number: u64,
    pub(crate) subject: Subject,
    /// The project folder, and the file that the tests go into.
    root: PathBuf,
    home: Home,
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
    /// Finds the place for the tests of the next one.
    finding: Option<Running>,
    /// How often a model was asked.
    count: u64,
}

/// Has tests written, tries them, and puts them into the file.
pub(crate) struct Writer {
    pub(crate) assistant: Rc<Assistant>,
    workspace: Rc<ProjectWorkspace>,
    inbox: Inbox,
    /// The computer with the files of the project.
    host: Host,
    pub(crate) state: RefCell<State>,
}

impl Writer {
    pub(crate) fn new(
        assistant: Rc<Assistant>,
        workspace: Rc<ProjectWorkspace>,
        inbox: Inbox,
        host: Host,
    ) -> Self {
        Self {
            assistant,
            workspace,
            inbox,
            host,
            state: RefCell::default(),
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

    /// Has tests written for the function at the caret. The view comes up once the
    /// place for them is known.
    pub(crate) fn write(&self, shell: &Shell) -> Result<(), String> {
        const NO_FUNCTION: &str = "Put the caret in a function that is not a test";
        let (session, root) = self.edited(shell)?;
        let caret = session.selection().ok_or(NO_FUNCTION)?.end;
        let text = session.text().to_string();
        let function = test_code::function_at(&text, caret).ok_or(NO_FUNCTION)?;
        let file = session.path();
        let subject = Subject {
            name: function.name,
            path: below(&root, &file).display().to_string(),
            first_line: text[..function.range.start].matches('\n').count() + 1,
            code: text[function.range].to_owned(),
            imports: Vec::new(),
            unsaved: session.status().dirty.then(|| text.clone()),
        };
        let find = FindHome {
            unsaved: unsaved(&root, shell).collect(),
            root: root.clone(),
            file,
            text,
        };
        let finding = self.host.ask(find, move |home, cx| {
            let Some(writer) = cx.services.get::<Self>() else {
                return;
            };
            match home {
                Ok(home) => writer.begin(subject, root, home, cx.shell),
                Err(problem) => cx.shell.report_failure(problem),
            }
        });
        self.state.borrow_mut().finding = Some(finding);
        Ok(())
    }

    /// Shows the view, and has the tests for `subject` written.
    fn begin(&self, mut subject: Subject, root: PathBuf, home: Home, shell: &mut Shell) {
        subject.imports.clone_from(&home.imports);
        self.state.borrow_mut().work = Some(Work {
            number: 0,
            subject,
            root,
            home,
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
    }

    /// Asks a model for the tests, once the user has chosen one.
    pub(crate) fn ask(&self) {
        let State { work, count, .. } = &mut *self.state.borrow_mut();
        let (Some(work), Some(by)) = (work, self.assistant.signature(ask::MODEL)) else {
            return;
        };
        *count += 1;
        let number = *count;
        let listener = (self.assistant.may_see(&work.subject.path))
            .and_then(|()| (self.assistant).listen(&ask::topic(work.root.clone()), &self.host))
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
            Heard::Stopped => {
                work.step = Step::Failed(STOPPED.into());
                return;
            }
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

    /// Runs the tests in `answer`, with the texts that the editors have.
    fn try_out(&self, work: &mut Work, answer: Answer, shell: &Shell) -> Result<Step, String> {
        work.price = answer.price;
        let tests = ask::tests(answer)?;
        let home = &work.home.file;
        let unsaved = unsaved(&work.root, shell)
            .filter(|(file, _)| file != home)
            .map(|(file, text)| (below(&work.root, &file).to_owned(), text));
        let open = opened(home, shell).map(|(_, session)| session.text().to_string());
        let codes: Vec<_> = (tests.tests.iter()).map(|test| test.code.clone()).collect();
        let names: Vec<_> = (codes.iter())
            .flat_map(|code| test_code::test_names(&test_code::for_trial(code)))
            .collect();
        let attempt = TryTests {
            plan: self.workspace.test_plan(home, &names)?,
            root: work.root.clone(),
            path: below(&work.root, home).to_owned(),
            text: open,
            section: work.home.section,
            unsaved: unsaved.collect(),
            imports: tests.imports.clone(),
            tests: codes,
        };
        let running = self.host.ask(attempt, |tried, cx| {
            if let Some(writer) = cx.services.get::<Self>() {
                writer.tried(tried);
            }
        });
        Ok(Step::Running {
            tests,
            _running: running,
        })
    }

    /// Takes what running the tests showed. Those that could not run come last.
    fn tried(&self, tried: Result<Tried, String>) {
        let mut state = self.state.borrow_mut();
        let Some(work) = state.work.as_mut() else {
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
            work.step = Step::Failed(STOPPED.into());
        }
    }

    /// Adds the tests in `rows` to their file as one edit, and brings the first
    /// of them into view. The next one is selected then. The file is opened
    /// first if it is not.
    pub(crate) fn insert(&self, rows: &[usize], shell: &mut Shell) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        let work = state.work.as_mut().ok_or("There are no tests")?;
        let Some((document, session)) = opened(&work.home.file, shell) else {
            work.waiting = rows.to_vec();
            open_source_file(shell, &work.home.file);
            return Ok(());
        };
        let code = |row: &usize| Some(work.tests.get(*row)?.proposed.code.as_str());
        let chosen: Vec<_> = rows.iter().filter_map(code).collect();
        if chosen.is_empty() {
            return Err("There is no test to insert".into());
        }
        let all: Vec<_> = (0..work.tests.len()).filter_map(|row| code(&row)).collect();
        let imports = test_code::needed(&work.imports, &all, &chosen);
        let text = session.text().to_string();
        let added = test_code::add(&text, work.home.section, &imports, &chosen)?;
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

/// The files below `root` whose text is not on disk yet, with that text.
fn unsaved<'a>(root: &'a Path, shell: &'a Shell) -> impl Iterator<Item = (PathBuf, String)> + 'a {
    (shell.documents().iter())
        .filter_map(|open| open.provider.session())
        .filter(move |session| session.status().dirty && session.path().starts_with(root))
        .map(|session| (session.path(), session.text().to_string()))
}

impl ModuleResource for Writer {
    /// Stops the tests that run.
    fn shutdown(&self) {
        self.state.take();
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
            Some(work) if !work.waiting.is_empty() && opened(&work.home.file, shell).is_some() => {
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
