//! Looks for the tests that run the lines of a package, and keeps what it learns.

use std::{
    cell::RefCell,
    iter,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};

use retrowork_host::work::Cancellation;
use retrowork_platform::{
    CommandContext, CommandError, DocumentId, Inbox, ModuleResource, Shell, ShutdownWorker,
    TableRow, Tone, ViewId, document_session::DocumentSession,
};
use retrowork_projects::{CoveringJob, CoveringNews, ProjectWorkspace, Scope, TestsOf};
use ropey::Rope;

use crate::{
    VIEW_TESTS,
    lines::{Found, Test},
};

/// How long news are collected until the window takes them in.
const PAUSE: Duration = Duration::from_millis(100);
/// The most searches whose results are kept.
const MAX_SEARCHES: usize = 8;
/// The most tests that are started at once, because their names go into a command.
pub(crate) const MAX_RUN: usize = 100;

const NOT_IN_PACKAGE: &str = "Open a source file of a project first";

/// The package whose lines are looked at.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Package {
    /// The project folder.
    pub(crate) root: PathBuf,
    pub(crate) name: String,
}

/// How far a search is.
pub(crate) enum Step {
    /// What the build tool does to build the tests, if it told that.
    Building(Option<String>),
    /// The tests run.
    Running,
    /// Why it ended before all tests ran.
    Failed(String),
    Done,
}

/// Stops a search when it is dropped.
struct Stop(Cancellation);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Looks at which lines of a package some tests run.
pub(crate) struct Search {
    number: u64,
    package: Package,
    of: TestsOf,
    pub(crate) step: Step,
    /// What is known. It is from the search before this one until the tests are built.
    pub(crate) found: Option<Found>,
    stop: Stop,
}

/// Identifies what an answer is about: a text, lines of it, and what was known.
type Question = (DocumentId, u64, Range<usize>, u64);

/// What is known about the lines that the user looks at.
pub(crate) struct Answer {
    pub(crate) package: Package,
    /// The name of the file.
    pub(crate) file: String,
    /// The lines, counted from zero.
    pub(crate) lines: Range<usize>,
    /// How many other packages have tests that can run them.
    pub(crate) others: usize,
    /// The tests that ran them, those that run the least code first.
    pub(crate) tests: Vec<Rc<Test>>,
    /// The same as rows of a table.
    pub(crate) rows: Rc<Vec<TableRow>>,
    pub(crate) has_code: bool,
    /// Whether the lines changed since the tests were built.
    pub(crate) is_edited: bool,
    /// Whether anything in the file did.
    pub(crate) is_older: bool,
}

/// A test that the user opened from the list. The list stays as it was while the
/// caret is there.
struct Opened {
    file: PathBuf,
    lines: Range<usize>,
    answer: Rc<Answer>,
    /// Whether the caret got there.
    is_reached: bool,
}

#[derive(Default)]
pub(crate) struct State {
    /// The latest search is the last one.
    searches: Vec<Search>,
    /// How many there were.
    count: u64,
    /// Grows whenever something becomes known.
    version: u64,
    answer: Option<(Question, Rc<Answer>)>,
    /// The test that is selected.
    selected: Option<(Scope, String)>,
    opened: Option<Opened>,
}

/// Knows which tests run which lines, once the user asked for that.
pub(crate) struct Finder {
    pub(crate) workspace: Rc<ProjectWorkspace>,
    inbox: Inbox,
    pub(crate) state: RefCell<State>,
    /// Runs the last search.
    thread: RefCell<Option<JoinHandle<()>>>,
}

/// The lines with the selected text or with the caret, counted from zero.
fn lines_of(session: &DocumentSession) -> Range<usize> {
    let caret = session.cursor().line.saturating_sub(1);
    session.selected_rows().unwrap_or(caret..caret + 1)
}

/// Runs `job`, and hands on what it tells. What it tells within a short time goes
/// together.
fn work(job: CoveringJob, stop: &Cancellation, number: u64, inbox: &Inbox) {
    // Without a window there is nobody to tell.
    let update = |change: Box<dyn FnOnce(&mut Search) + Send>| {
        let _ = inbox.post_blocking(Box::new(move |cx| {
            if let Some(finder) = cx.services.get::<Finder>() {
                finder.update(number, change);
            }
        }));
    };
    let (sender, news) = mpsc::channel();
    let ended = thread::scope(|scope| {
        let job = scope.spawn(move || {
            job(stop, &|news| {
                let _ = sender.send(news);
            })
        });
        while let Ok(first) = news.recv() {
            thread::sleep(PAUSE);
            let news: Vec<_> = iter::once(first).chain(news.try_iter()).collect();
            update(Box::new(|search| {
                news.into_iter().for_each(|news| search.hear(news));
            }));
        }
        let panicked = |_| Err("This ended unexpectedly".into());
        job.join().unwrap_or_else(panicked)
    });
    update(Box::new(|search| {
        search.step = ended.map_or_else(Step::Failed, |()| Step::Done);
    }));
}

impl Search {
    pub(crate) fn is_running(&self) -> bool {
        matches!(self.step, Step::Building(_) | Step::Running)
    }

    fn hear(&mut self, news: CoveringNews) {
        match news {
            CoveringNews::Building(doing) => self.step = Step::Building(Some(doing)),
            CoveringNews::Built { tests, sources } => {
                self.step = Step::Running;
                self.found = Some(Found::new(tests, sources));
            }
            CoveringNews::Ran(test) => {
                if let Some(found) = &mut self.found {
                    found.add(test);
                }
            }
        }
    }
}

impl State {
    /// What was looked for about `package` in the tests of `of`.
    pub(crate) fn search(&self, package: &Package, of: TestsOf) -> Option<&Search> {
        (self.searches.iter()).find(|search| search.of == of && search.package == *package)
    }

    /// The row of the selected test.
    pub(crate) fn selected(&self, answer: &Answer) -> usize {
        let is_selected = |test: &Rc<Test>| {
            (self.selected.as_ref())
                .is_some_and(|(scope, name)| test.scope == *scope && test.name == *name)
        };
        answer.tests.iter().position(is_selected).unwrap_or(0)
    }
}

impl Finder {
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>, inbox: Inbox) -> Self {
        Self {
            workspace,
            inbox,
            state: RefCell::default(),
            thread: RefCell::default(),
        }
    }

    /// The package that has `file`.
    fn package_of(&self, file: &Path) -> Option<Package> {
        let names = self
            .workspace
            .packages_with_tests(file, TestsOf::OwnPackage);
        Some(Package {
            root: self.workspace.root_of(file)?,
            name: names.into_iter().next()?,
        })
    }

    /// The file that the user looks at, with its package.
    fn looked_at(&self, shell: &Shell) -> Result<(PathBuf, Package), String> {
        let session = (shell.active_document()).and_then(|document| document.provider.session());
        let file = session.ok_or(NOT_IN_PACKAGE)?.path();
        let package = self.package_of(&file).ok_or(NOT_IN_PACKAGE)?;
        Ok((file, package))
    }

    pub(crate) fn can_show(&self, shell: &Shell) -> Result<(), String> {
        self.looked_at(shell).map(drop)
    }

    /// Shows the pane. Looks for the tests if nothing is known about the package.
    pub(crate) fn show(self: &Rc<Self>, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (_, package) = self.looked_at(cx.shell).map_err(CommandError::Failed)?;
        cx.shell.show_view(ViewId::literal(VIEW_TESTS));
        let is_known = (self.state.borrow().search(&package, TestsOf::OwnPackage))
            .is_some_and(|search| search.found.is_some() || search.is_running());
        if is_known {
            return Ok(());
        }
        self.find(TestsOf::OwnPackage, cx)
    }

    /// Finds out which tests of `of` run which lines of the package that the user
    /// looks at. Files are saved first.
    pub(crate) fn find(
        self: &Rc<Self>,
        of: TestsOf,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let (file, package) = self.looked_at(cx.shell).map_err(CommandError::Failed)?;
        let finder = Rc::clone(self);
        (self.workspace).find_covering_tests(&file, of, cx, move |job, cx| {
            if let Err(problem) = finder.start(package.clone(), of, job) {
                cx.shell.report_failure(problem);
            }
        })
    }

    /// Runs `job` on a thread, once the search before this one has ended.
    fn start(&self, package: Package, of: TestsOf, job: CoveringJob) -> Result<(), String> {
        self.stop();
        let state = &mut *self.state.borrow_mut();
        state.count += 1;
        state.version += 1;
        let (number, stop) = (state.count, Cancellation::default());
        let (stopped, inbox) = (stop.clone(), self.inbox.clone());
        let former = self.thread.take();
        let thread = thread::Builder::new()
            .name("line-tests".into())
            .spawn(move || {
                if let Some(former) = former {
                    let _ = former.join();
                }
                work(job, &stopped, number, &inbox);
            })
            .map_err(|error| format!("Cannot start a thread: {error}"))?;
        self.thread.replace(Some(thread));
        let known = (state.searches.iter())
            .position(|search| search.of == of && search.package == package)
            .map(|former| state.searches.remove(former));
        if state.searches.len() == MAX_SEARCHES {
            state.searches.remove(0);
        }
        state.searches.push(Search {
            number,
            package,
            of,
            step: Step::Building(None),
            found: known.and_then(|former| former.found),
            stop: Stop(stop),
        });
        Ok(())
    }

    /// Changes the search with this number, unless another one took its place.
    fn update(&self, number: u64, change: impl FnOnce(&mut Search)) {
        let state = &mut *self.state.borrow_mut();
        if let Some(search) = (state.searches.iter_mut()).find(|search| search.number == number) {
            change(search);
            state.version += 1;
        }
    }

    /// Ends the search that runs. What it found stays.
    pub(crate) fn stop(&self) {
        for search in &self.state.borrow().searches {
            search.stop.0.cancel();
        }
    }

    /// What is known about the lines that the user looks at, if they belong to a
    /// package.
    pub(crate) fn answer(&self, shell: &Shell) -> Option<Rc<Answer>> {
        let document = shell.active_document()?;
        let session = document.provider.session()?;
        let (file, lines) = (session.path(), lines_of(&session));
        let state = &mut *self.state.borrow_mut();
        if let Some(opened) = &mut state.opened {
            if opened.file == file && opened.lines == lines {
                opened.is_reached = true;
                return Some(Rc::clone(&opened.answer));
            }
            if opened.is_reached {
                state.opened = None;
            }
        }
        let question = (
            document.id,
            session.revision(),
            lines.clone(),
            state.version,
        );
        if let Some((known, answer)) = &state.answer
            && *known == question
        {
            return Some(Rc::clone(answer));
        }
        let answer = Rc::new(self.look_up(&state.searches, &file, &session.text(), lines)?);
        state.answer = Some((question, Rc::clone(&answer)));
        Some(answer)
    }

    /// Looks up what the `searches` found about `lines` of `text`, which `file` has
    /// now.
    fn look_up(
        &self,
        searches: &[Search],
        file: &Path,
        text: &Rope,
        lines: Range<usize>,
    ) -> Option<Answer> {
        let package = self.package_of(file)?;
        let path = file.canonicalize().unwrap_or_else(|_| file.to_owned());
        let found = (searches.iter())
            .filter(|search| search.package == package)
            .filter_map(|search| search.found.as_ref());
        let about: Vec<_> = found
            .map(|found| found.about(&path, text, &lines))
            .collect();
        let mut tests: Vec<_> = (about.iter())
            .flat_map(|about| about.tests.clone())
            .collect();
        tests.sort_by_key(|test| test.amount);
        let row = |test: &Rc<Test>| {
            let target = self.workspace.target_name(&package.root, &test.scope);
            let (result, tone) = match test.passed {
                true => ("passes", Tone::Normal),
                false => ("fails", Tone::Error),
            };
            TableRow {
                cells: vec![test.name.clone(), target, result.into()],
                tone,
                kind: None,
            }
        };
        let others = (self.workspace).packages_with_tests(file, TestsOf::OtherPackages);
        Some(Answer {
            file: file.file_name()?.to_string_lossy().into_owned(),
            lines,
            others: others.len(),
            rows: Rc::new(tests.iter().map(row).collect()),
            tests,
            has_code: about.iter().any(|about| about.has_code),
            is_edited: about.iter().any(|about| about.is_edited),
            is_older: about.iter().any(|about| about.is_older),
            package,
        })
    }

    /// Selects the test in `row` of the list.
    pub(crate) fn select(&self, row: usize, shell: &Shell) {
        let answer = self.answer(shell);
        let test = answer.as_ref().and_then(|answer| answer.tests.get(row));
        if let Some(test) = test {
            self.state.borrow_mut().selected = Some((test.scope.clone(), test.name.clone()));
        }
    }

    /// Opens the test in `row` of the list.
    pub(crate) fn open(&self, row: usize, shell: &mut Shell) -> Result<(), String> {
        self.select(row, shell);
        let answer = self.answer(shell).ok_or(NOT_IN_PACKAGE)?;
        let test = answer
            .tests
            .get(row)
            .ok_or("The test is not listed any more")?;
        let root = &answer.package.root;
        let place = (self.workspace).open_target_test(root, &test.scope, &test.name, shell)?;
        self.state.borrow_mut().opened = Some(Opened {
            file: place.file,
            lines: place.line - 1..place.line,
            answer,
            is_reached: false,
        });
        Ok(())
    }

    pub(crate) fn can_run(&self, shell: &Shell) -> Result<(), String> {
        let answer = self.answer(shell).ok_or(NOT_IN_PACKAGE)?;
        if answer.tests.is_empty() {
            return Err("No test is known that runs this line".into());
        }
        Ok(())
    }

    /// Runs the tests that are listed, or the first of them if there are many.
    pub(crate) fn run(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.can_run(cx.shell).map_err(CommandError::Failed)?;
        let Some(answer) = self.answer(cx.shell) else {
            return Ok(());
        };
        let tests = answer.tests.iter().take(MAX_RUN);
        let tests: Vec<_> = tests
            .map(|test| (test.scope.clone(), test.name.clone()))
            .collect();
        self.workspace
            .run_target_tests(&answer.package.root, &tests, cx)
    }
}

impl ModuleResource for Finder {
    fn shutdown(&self) {
        self.stop();
    }

    /// The program ends once nothing runs any more and its files are deleted.
    fn begin_shutdown(&self) -> Option<ShutdownWorker> {
        self.shutdown();
        self.thread.take().map(ShutdownWorker::from)
    }
}
