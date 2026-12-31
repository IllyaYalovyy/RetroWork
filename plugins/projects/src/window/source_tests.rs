//! Runs and debugs what a source has: at the caret, and from the marks beside its tests.

use retrowork_platform::{
    DocumentId, GutterClick, GutterMark, GutterShape, document_session::DocumentSession,
};
use serde_json::Value;

use super::*;
use crate::{ActionId, Scope, SourceRunnable, TestOutcome};

/// The kind of the mark beside a test in the editor. Items in the menu of this kind get the
/// [`GutterClick`] as their arguments.
pub const TEST_MARK: &str = "test";

/// Something in a source that can run, in an open project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceItem {
    /// A program, a test or a module of tests, with the name that the results have.
    pub runnable: SourceRunnable,
    /// The folder of its project.
    pub root: PathBuf,
    /// The target that has it.
    pub scope: Scope,
    /// What a run needs besides, as the provider of the project understands it.
    pub arguments: Vec<String>,
}

impl SourceItem {
    pub(super) fn action(&self) -> ActionId {
        match self.runnable {
            SourceRunnable::Item(_) => ActionId::RUN,
            SourceRunnable::Test(..) | SourceRunnable::TestModule(_) => ActionId::TEST,
        }
    }
}

/// A single test in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceTest {
    /// The line that declares it, from 1. A macro can declare several in one.
    pub line: usize,
    /// How it runs, or what the user has to do for that.
    pub item: Result<SourceItem, String>,
}

/// Knows the tests in the sources of a language. Each function fails with the reason why
/// nothing is known about the text as it is now, such as an analysis that still runs. They
/// are called often, so they have to answer from what is known already.
pub trait SourceTests {
    /// Changes when [`Self::in_file`] may tell something else about the same text.
    fn revision(&self, shell: &Shell, document: DocumentId) -> Result<u64, String>;

    /// The single tests in a file.
    fn in_file(&self, shell: &Shell, document: DocumentId) -> Result<Vec<SourceTest>, String>;

    /// The innermost test, module of tests or program around `place`.
    fn at(
        &self,
        shell: &Shell,
        document: DocumentId,
        place: TextPoint,
    ) -> Result<SourceItem, String>;
}

/// Which test of the file in front is meant.
#[derive(Clone, Copy, Debug)]
pub enum TestPlace<'a> {
    /// The one around the caret.
    Caret,
    /// The one of a mark, from the arguments of a command in the menu of [`TEST_MARK`].
    Mark(Option<&'a Value>),
}

/// The document, its text, what is known of its tests, and the results.
pub(super) type Marked = (DocumentId, u64, u64, u64);

/// A file whose language knows its tests.
struct TestedFile {
    document: DocumentId,
    session: DocumentSession,
    tests: Contributed<Rc<dyn SourceTests>>,
}

impl TestedFile {
    fn ask<T>(
        &self,
        question: impl FnOnce(&dyn SourceTests) -> Result<T, String>,
    ) -> Result<T, String> {
        (self.tests.call(|tests| question(&**tests))).unwrap_or_else(|it| Err(it.to_string()))
    }
}

impl ProjectWorkspace {
    /// Adds what knows the tests in files with this extension.
    pub fn register_source_tests(
        &self,
        cx: &mut ActivationContext<'_>,
        extension: &'static str,
        tests: Rc<dyn SourceTests>,
    ) -> Result<(), ActivationError> {
        self.source_tests.register(cx, extension, tests)
    }

    fn tested_file(&self, shell: &Shell) -> Result<TestedFile, String> {
        let document = shell.active_document().ok_or("open a source file")?;
        let file = document.backing_file().ok_or("open a saved source file")?;
        let tests = (file.extension())
            .and_then(|extension| self.source_tests.get(extension.to_str()?))
            .ok_or("nothing is known about tests in files of this kind")?;
        let session = document.provider.session().ok_or("open a source file")?;
        Ok(TestedFile {
            document: document.id,
            session,
            tests,
        })
    }

    fn at_caret(&self, shell: &Shell) -> Result<SourceItem, String> {
        let file = self.tested_file(shell)?;
        let caret = file.session.cursor();
        let item = file.ask(|tests| tests.at(shell, file.document, caret))?;
        self.source_action_available(&item.root, &item.action(), &item.scope)?;
        Ok(item)
    }

    /// The test beside the mark that `args` name.
    fn at_mark(&self, shell: &Shell, args: Option<&Value>) -> Result<SourceItem, String> {
        let click: GutterClick = serde_json::from_value(args.cloned().unwrap_or(Value::Null))
            .map_err(|_| "choose a test in the source gutter")?;
        let file = self.tested_file(shell)?;
        if (click.document, click.revision) != (file.document, file.session.revision()) {
            return Err("the test declaration changed; reopen its gutter menu".into());
        }
        let tests = file.ask(|tests| tests.in_file(shell, file.document))?;
        let mut tests = tests.into_iter().filter(|test| test.line == click.line);
        let test = tests.next().ok_or("no test on this line")?;
        if tests.next().is_some() {
            return Err("more than one test on this line; use Test at Cursor".into());
        }
        test.item
    }

    /// Explains why the test at `place` cannot be debugged now.
    pub fn debug_source_test_available(
        &self,
        shell: &Shell,
        place: TestPlace<'_>,
    ) -> Result<(), String> {
        match place {
            TestPlace::Caret => self.debug_source_request(&self.at_caret(shell)?).map(drop),
            TestPlace::Mark(args) => {
                self.source_test_available(&ActionId::DEBUG_TEST, self.at_mark(shell, args)?)
            }
        }
    }

    /// Builds the program with the test at `place` and delivers it like [`Self::debug`]. A
    /// test that was chosen by its mark uses the active run configuration.
    pub fn debug_source_test(
        &self,
        place: TestPlace<'_>,
        cx: &mut CommandContext<'_>,
        ready: impl Fn(DebugProgram, &mut CommandContext<'_>) + 'static,
    ) -> Result<(), CommandError> {
        match place {
            TestPlace::Caret => {
                let item = self.at_caret(cx.shell).map_err(CommandError::Failed)?;
                self.debug_source(&item, cx, ready)
            }
            TestPlace::Mark(args) => {
                let item = self.at_mark(cx.shell, args).map_err(CommandError::Failed)?;
                self.launch_source_test(item, cx, Some(ready))
            }
        }
    }

    /// Keeps a mark beside each test of the file in front, which shows how it ended when it
    /// ran last. The marks stay until there are new ones, also while an analysis starts anew.
    pub(super) fn mark_tests(&self, cx: &mut CommandContext<'_>) {
        let Ok(file) = self.tested_file(cx.shell) else {
            return;
        };
        let (document, text) = (file.document, file.session.revision());
        let Ok(known) = file.ask(|tests| tests.revision(cx.shell, document)) else {
            return;
        };
        let next = (document, text, known, self.test_outcomes_revision());
        if self.marked_tests.get() == Some(next) {
            return;
        }
        let Ok(tests) = file.ask(|tests| tests.in_file(cx.shell, document)) else {
            return;
        };
        let mut lines = BTreeMap::new();
        for test in tests {
            // A failure among several tests in one line counts.
            let last = lines.entry(test.line).or_insert(None);
            if *last != Some(TestOutcome::Failed) {
                *last = test
                    .item
                    .ok()
                    .and_then(|it| self.last_outcome(&it))
                    .or(*last);
            }
        }
        let marks = lines.into_iter().map(|(line, last)| mark(line, last));
        if (cx.set_gutter_snapshot(document, "tests", text, marks.collect())).is_ok() {
            self.marked_tests.set(Some(next));
        }
    }

    fn last_outcome(&self, test: &SourceItem) -> Option<TestOutcome> {
        let SourceRunnable::Test(name, _) = &test.runnable else {
            return None;
        };
        self.test_outcome(&test.root, &test.scope, name)
    }
}

/// The mark of a test in `line` that ended with `last` when it ran last.
fn mark(line: usize, last: Option<TestOutcome>) -> (GutterMark, Tone) {
    let (icon, tone, result) = match last {
        Some(TestOutcome::Passed) => ("circle-check", Tone::Success, "Passed. "),
        Some(TestOutcome::Failed) => ("circle-x", Tone::Error, "Failed. "),
        Some(TestOutcome::Ignored) | None => ("play", Tone::Success, ""),
    };
    let mark = GutterMark {
        line,
        kind: TEST_MARK.into(),
        description: format!("{result}Run or debug this test"),
        shape: GutterShape::Icon(icon),
    };
    (mark, tone)
}

/// Adds the commands that run what is at the caret or beside a mark.
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let run = CommandId::literal("projects.run-at-cursor");
    let test = CommandId::literal("projects.test-at-cursor");
    for (item, title, command, order) in [
        ("run-at-cursor", "Run at Cursor", &run, 100),
        ("test-at-cursor", "Test at Cursor", &test, 101),
    ] {
        let (runs, asked) = (Rc::clone(workspace), Rc::clone(workspace));
        cx.register_command(
            CommandDefinition::new(command.clone(), title, move |cx| {
                let item = runs.at_caret(cx.shell).map_err(CommandError::Failed)?;
                runs.launch_source(item, cx)
            })
            .available_when(move |shell, _, _| asked.at_caret(shell).map(drop)),
        )?;
        let menu = MenuId::literal(MENU_RUN);
        cx.menu_item(menu, item, title, command.clone(), None, order)?;
    }
    cx.key_binding("ctrl-shift-f10", run, None)?;

    let command = CommandId::literal("projects.run-test-from-gutter");
    let (runs, asked) = (Rc::clone(workspace), Rc::clone(workspace));
    let title = "Run Test";
    cx.register_command(
        CommandDefinition::new(command.clone(), title, move |cx| {
            let test = (runs.at_mark(cx.shell, cx.args)).map_err(CommandError::Failed)?;
            let debugger = None::<fn(DebugProgram, &mut CommandContext<'_>)>;
            runs.launch_source_test(test, cx, debugger)
        })
        .available_when(move |shell, _, args| {
            asked.source_test_available(&ActionId::TEST, asked.at_mark(shell, args)?)
        }),
    )?;
    let menu = MenuContext::Gutter(TEST_MARK.into());
    cx.context_menu_item(menu, "run", title, command, None, 10)
}
