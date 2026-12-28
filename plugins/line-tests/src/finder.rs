//! Looks for the tests that run the lines of a package, and keeps what it learns.

use std::{
    cell::RefCell,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::work::Told;
use retrowork_platform::{
    CommandContext, CommandError, DocumentId, ModuleResource, Shell, TableRow, Tone, ViewId,
    document_session::DocumentSession,
    host::{Host, Running},
};
use retrowork_projects::{CoveringNews, FindCoveringTests, ProjectWorkspace, Scope, TestsOf};
use ropey::Rope;

use crate::{
    VIEW_TESTS,
    lines::{Found, Test},
};

/// The most searches whose results are kept.
const MAX_SEARCHES: usize = 8;
/// The most tests that are started at once, because their names go into a command.
pub(crate) const MAX_RUN: usize = 100;

const NOT_IN_PACKAGE: &str = "Open a source file of a project first";
const STOPPED: &str = "This was stopped";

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

/// Looks at which lines of a package some tests run.
pub(crate) struct Search {
    number: u64,
    package: Package,
    of: TestsOf,
    pub(crate) step: Step,
    /// What is known. It is from the search before this one until the tests are built.
    pub(crate) found: Option<Found>,
    /// Finds more. Dropping it ends that.
    running: Option<Running>,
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
    host: Host,
    pub(crate) state: RefCell<State>,
}

/// The lines with the selected text or with the caret, counted from zero.
fn lines_of(session: &DocumentSession) -> Range<usize> {
    let caret = session.cursor().line.saturating_sub(1);
    session.selected_rows().unwrap_or(caret..caret + 1)
}

impl Search {
    pub(crate) fn is_running(&self) -> bool {
        matches!(self.step, Step::Building(_) | Step::Running)
    }

    fn hear(&mut self, told: Told<Vec<CoveringNews>, Result<(), String>>) {
        let news = match told {
            Told::Event(news) => news,
            Told::Ended(ended) => {
                self.running = None;
                self.step = ended.map_or_else(Step::Failed, |()| Step::Done);
                return;
            }
        };
        for news in news {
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
    pub(crate) fn new(workspace: Rc<ProjectWorkspace>, host: Host) -> Self {
        Self {
            workspace,
            host,
            state: RefCell::default(),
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
        (self.workspace).find_covering_tests(&file, of, cx, move |asked, _| {
            finder.start(package.clone(), of, asked);
        })
    }

    /// Starts to find what is `asked`. This ends the search before.
    fn start(&self, package: Package, of: TestsOf, asked: FindCoveringTests) {
        self.stop();
        let state = &mut *self.state.borrow_mut();
        state.count += 1;
        state.version += 1;
        let number = state.count;
        let running = self.host.start(asked, move |told, cx| {
            let Some(finder) = cx.services.get::<Finder>() else {
                return;
            };
            let state = &mut *finder.state.borrow_mut();
            let mut searches = state.searches.iter_mut();
            if let Some(search) = searches.find(|search| search.number == number) {
                search.hear(told);
                state.version += 1;
            }
        });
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
            running: Some(running),
        });
    }

    /// Ends the search that runs. What it found stays.
    pub(crate) fn stop(&self) {
        let state = &mut *self.state.borrow_mut();
        for search in (state.searches.iter_mut()).filter(|search| search.is_running()) {
            search.running = None;
            search.step = Step::Failed(STOPPED.into());
            state.version += 1;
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
        // The tools tell a source by its path without links.
        let source = document.backing_file().unwrap_or(&file);
        let answer = self.look_up(&state.searches, &file, source, &session.text(), lines)?;
        let answer = Rc::new(answer);
        state.answer = Some((question, Rc::clone(&answer)));
        Some(answer)
    }

    /// Looks up what the `searches` found about `lines` of `text`, which `file` has
    /// now. The searches know it as `source`.
    fn look_up(
        &self,
        searches: &[Search],
        file: &Path,
        source: &Path,
        text: &Rope,
        lines: Range<usize>,
    ) -> Option<Answer> {
        let package = self.package_of(file)?;
        let found = (searches.iter())
            .filter(|search| search.package == package)
            .filter_map(|search| search.found.as_ref());
        let about: Vec<_> = found
            .map(|found| found.about(source, text, &lines))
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
    pub(crate) fn open(
        self: &Rc<Self>,
        row: usize,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), String> {
        self.select(row, cx.shell);
        let answer = self.answer(cx.shell).ok_or(NOT_IN_PACKAGE)?;
        let test = answer
            .tests
            .get(row)
            .ok_or("The test is not listed any more")?;
        let (root, scope) = (&answer.package.root, &test.scope);
        let (finder, kept) = (Rc::downgrade(self), Rc::clone(&answer));
        self.workspace
            .open_target_test(root, scope, &test.name, cx, move |place| {
                if let Some(finder) = finder.upgrade() {
                    finder.state.borrow_mut().opened = Some(Opened {
                        file: place.file,
                        lines: place.line - 1..place.line,
                        answer: kept,
                        is_reached: false,
                    });
                }
            })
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
}
