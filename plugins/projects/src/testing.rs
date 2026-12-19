//! Results of the last test run, assembled from the provider's test events,
//! and the Test Results view that lists them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::*;
use crate::model::{TestCounts, TestEvent, TestOutcome};

/// Tests kept per run; later results are counted, not listed.
pub(super) const MAX_TESTS: usize = 20_000;
/// Captured output lines kept per test.
const MAX_LINES_PER_TEST: usize = 500;

/// A test's state as far as the output tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TestState {
    /// Started, with no result yet.
    Running,
    Done(TestOutcome),
}

#[derive(Debug)]
struct TestCase {
    name: String,
    state: TestState,
    location: Option<Location>,
    output: Vec<String>,
    dropped_lines: usize,
    /// Whether its captured-output block has been opened.
    block: bool,
}

#[derive(Debug)]
struct Suite {
    name: String,
    /// Runs only this suite, when the provider named one.
    scope: Option<Scope>,
    /// The target named by build output when the suite header is ambiguous.
    debug_scope: Option<Scope>,
    planned: Option<usize>,
    reported: Option<TestCounts>,
    tests: Vec<TestCase>,
    /// Position of each test in `tests`, by name.
    index: HashMap<String, usize>,
    /// Whether the harness has started listing captured output, after its
    /// `failures:` or `successes:` heading.
    sections: bool,
    /// Tests whose captured output holds lines that look like harness
    /// output; they are kept as output and change no result.
    harness_like: BTreeSet<String>,
    unattributed_panic: bool,
}

impl Suite {
    fn new(name: String, scope: Option<Scope>) -> Self {
        Self {
            name,
            debug_scope: scope.clone(),
            scope,
            planned: None,
            reported: None,
            tests: Vec::new(),
            index: HashMap::new(),
            sections: false,
            harness_like: BTreeSet::new(),
            unattributed_panic: false,
        }
    }

    /// Whether the harness may start the captured output of `name` now: an
    /// existing row of this suite with a result whose block has not opened.
    fn opens(&self, name: &str) -> Option<usize> {
        let position = *self.index.get(name)?;
        let case = &self.tests[position];
        (self.sections && !case.block && case.state != TestState::Running).then_some(position)
    }

    fn counts(&self) -> (TestCounts, usize) {
        let mut counts = TestCounts::default();
        let mut running = 0;
        for test in &self.tests {
            match test.state {
                TestState::Running => running += 1,
                TestState::Done(TestOutcome::Passed) => counts.passed += 1,
                TestState::Done(TestOutcome::Failed) => counts.failed += 1,
                TestState::Done(TestOutcome::Ignored) => counts.ignored += 1,
            }
        }
        (counts, running)
    }

    /// Says where the listed results or output may be incomplete or wrong.
    /// Empty when they match what the suite reported.
    fn note(&self, finished: bool) -> String {
        let mut notes = vec![self.results_note(finished)];
        if !self.harness_like.is_empty() {
            let names: Vec<&str> = self.harness_like.iter().map(String::as_str).collect();
            notes.push(format!(
                "output of {} has lines that look like harness output, kept as output",
                names.join(", ")
            ));
        }
        if self.unattributed_panic {
            notes.push(
                "test output is incomplete; unattributed panic output is in Build Output".into(),
            );
        }
        notes.retain(|note| !note.is_empty());
        notes.join("; ")
    }

    fn results_note(&self, finished: bool) -> String {
        let (counts, running) = self.counts();
        let recognized = counts.passed + counts.failed + counts.ignored;
        if self.planned.is_none() && self.tests.is_empty() {
            return if finished {
                "output not recognized as test results; see Build Output".into()
            } else {
                String::new()
            };
        }
        if let Some(reported) = self.reported
            && reported != counts
        {
            return format!(
                "the suite reported {}; {recognized} recognized",
                counts_text(reported)
            );
        }
        match self.planned {
            Some(planned) if finished && self.reported.is_none() && planned != recognized => {
                format!("{planned} announced, {recognized} finished")
            }
            _ if finished && running > 0 => format!("{running} without a result"),
            _ => String::new(),
        }
    }
}

/// Whether every test `inner` runs is also run by `outer`.
fn within(inner: &Scope, outer: &Scope) -> bool {
    match (outer, inner) {
        (Scope::Project, _) => true,
        (Scope::Unit(outer), Scope::Unit(unit) | Scope::Target { unit, .. }) => outer == unit,
        (outer, inner) => outer == inner,
    }
}

/// Tests chosen for a rerun and the scope that runs only them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) scope: Scope,
    pub(crate) tests: Vec<String>,
}

fn counts_text(counts: TestCounts) -> String {
    format!(
        "{} passed, {} failed, {} ignored",
        counts.passed, counts.failed, counts.ignored
    )
}

/// A possible end of a captured-output block: the `failures:` or
/// `successes:` line and what followed it, held until the harness's list of
/// names and its summary confirm it. Every line is checked, but at most
/// [`MAX_LINES_PER_TEST`] are kept and the rest counted, so a long list
/// still ends the block.
#[derive(Debug, Default)]
struct HeldEnd {
    lines: Vec<String>,
    overflow: usize,
    /// Whether a line named a test of the suite, as the harness's list does.
    names: bool,
}

impl HeldEnd {
    fn push(&mut self, text: &str) {
        if self.lines.len() < MAX_LINES_PER_TEST {
            self.lines.push(text.to_owned());
        } else {
            self.overflow += 1;
        }
    }
}

/// The last test run of one project: what ran and every result its output
/// reported. Lines and tests beyond the limits are counted, not kept.
pub(crate) struct TestRun {
    /// The task that produces this run's events.
    pub(crate) generation: u64,
    /// What the run launched, so a rerun runs the same tests in the same
    /// project whatever is selected now.
    pub(crate) launch: crate::actions::Launch,
    /// Whether this result is an exit status for a program.
    pub(crate) program: bool,
    title: String,
    command: String,
    error: Option<String>,
    suites: Vec<Suite>,
    /// Executable paths reported by this run. Conflicting targets are unresolved.
    executables: BTreeMap<PathBuf, Option<Scope>>,
    /// Tests kept in all suites, at most [`MAX_TESTS`].
    kept: usize,
    /// The test whose captured output is being read, as suite and test index.
    capturing: Option<(usize, usize)>,
    /// Whether the last captured line was blank, as the harness leaves it
    /// before the next block.
    after_blank: bool,
    /// A possible end of the open block; `None` while no end is held.
    held: Option<HeldEnd>,
    outcome: Option<TaskOutcome>,
    dropped_tests: usize,
    /// The selected Test Results node.
    pub(crate) selected: Option<String>,
    /// Nodes whose expansion the user changed.
    toggled: BTreeSet<String>,
}

impl TestRun {
    pub(crate) fn new(
        generation: u64,
        title: String,
        command: String,
        launch: crate::actions::Launch,
    ) -> Self {
        Self {
            generation,
            launch,
            program: false,
            title,
            command,
            error: None,
            suites: Vec::new(),
            executables: BTreeMap::new(),
            kept: 0,
            capturing: None,
            after_blank: false,
            held: None,
            outcome: None,
            dropped_tests: 0,
            selected: None,
            toggled: BTreeSet::new(),
        }
    }

    fn suite(&mut self) -> &mut Suite {
        if self.suites.is_empty() {
            self.suites.push(Suite::new("tests".into(), None));
        }
        self.suites.last_mut().expect("a suite exists")
    }

    /// The index of test `name` in the current suite, added when missing.
    /// `None` once [`MAX_TESTS`] are kept.
    fn test(&mut self, name: &str) -> Option<(usize, usize)> {
        let full = self.kept >= MAX_TESTS;
        let suite_index = self.suites.len().max(1) - 1;
        let suite = self.suite();
        if let Some(&index) = suite.index.get(name) {
            return Some((suite_index, index));
        }
        if full {
            self.dropped_tests += 1;
            return None;
        }
        suite.index.insert(name.to_owned(), suite.tests.len());
        suite.tests.push(TestCase {
            name: name.to_owned(),
            state: TestState::Running,
            location: None,
            output: Vec::new(),
            dropped_lines: 0,
            block: false,
        });
        let position = suite.tests.len() - 1;
        self.kept += 1;
        Some((suite_index, position))
    }

    fn case(&mut self, (suite, test): (usize, usize)) -> &mut TestCase {
        &mut self.suites[suite].tests[test]
    }

    /// Reads what one output line of this run means. While a test's captured
    /// output is open, the line belongs to that test unless the harness's
    /// own structure confirms it: a block starts only for a known test with
    /// a result, after a blank line; an end counts only once the harness's
    /// list of names and its summary follow. Anything else that looks like
    /// harness output is kept as the test's output, changes no result and is
    /// named in the suite's note.
    pub(crate) fn read(&mut self, line: &[Interpretation]) {
        let event = line.iter().find_map(|item| match item {
            Interpretation::Test(event) => Some(event.clone()),
            _ => None,
        });
        let texts: Vec<&str> = (line.iter())
            .filter_map(|item| match item {
                Interpretation::Line { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let Some((suite, _)) = self.capturing else {
            if let Some(event) = event {
                self.apply(event);
            }
            return;
        };
        if self.held.is_some() && self.confirm_end(suite, event.as_ref(), &texts) {
            return;
        }
        match event {
            Some(TestEvent::OutputEnd) => {
                let mut held = HeldEnd::default();
                for text in texts {
                    held.push(text);
                }
                self.held = Some(held);
                return;
            }
            Some(TestEvent::OutputStart(name)) if self.after_blank => {
                if let Some(position) = self.suites[suite].opens(&name) {
                    self.open((suite, position));
                    return;
                }
                self.harness_like();
            }
            Some(TestEvent::Panicked { ref test, .. })
                if self.suites[suite]
                    .index
                    .get(test)
                    .is_some_and(|&index| self.capturing != Some((suite, index))) =>
            {
                self.suites[suite].unattributed_panic = true;
                return;
            }
            Some(panicked @ TestEvent::Panicked { .. }) => self.apply(panicked),
            Some(_) => self.harness_like(),
            None => {}
        }
        for text in texts {
            self.keep(text);
        }
    }

    /// Reads a line while a possible end of the block is held. Returns
    /// whether the line was taken: as part of the harness's list, or as the
    /// summary or next heading that confirms the end. Any other line shows the
    /// held lines were the test's own output, and they are kept as such.
    fn confirm_end(&mut self, suite: usize, event: Option<&TestEvent>, texts: &[&str]) -> bool {
        let listed_names = self.held.as_ref().is_some_and(|held| held.names);
        match event {
            Some(TestEvent::Summary(counts)) if listed_names => {
                self.close();
                self.suites[suite].reported = Some(*counts);
                return true;
            }
            // `successes:` listed, `failures:` follows.
            Some(TestEvent::OutputEnd) if listed_names => {
                self.close();
                return true;
            }
            None => {
                let listed = texts.iter().all(|text| {
                    text.trim().is_empty()
                        || text
                            .strip_prefix("    ")
                            .is_some_and(|name| self.suites[suite].index.contains_key(name))
                });
                if listed {
                    let held = self.held.get_or_insert_default();
                    held.names |= texts.iter().any(|text| !text.trim().is_empty());
                    for text in texts {
                        held.push(text);
                    }
                    return true;
                }
            }
            _ => {}
        }
        self.restore();
        false
    }

    /// Ends the open block as the harness confirmed it.
    fn close(&mut self) {
        self.held = None;
        self.capturing = None;
    }

    /// Opens the captured output of the test at `index`.
    fn open(&mut self, index: (usize, usize)) {
        self.case(index).block = true;
        self.capturing = Some(index);
        self.after_blank = false;
    }

    /// Puts held lines back as output of the test being read, counting
    /// those that were not kept.
    fn restore(&mut self) {
        let Some(held) = self.held.take() else {
            return;
        };
        self.harness_like();
        for text in &held.lines {
            self.keep(text);
        }
        if let Some(index) = self.capturing {
            self.case(index).dropped_lines += held.overflow;
        }
    }

    /// Notes that the test being read printed lines that look like harness
    /// output.
    fn harness_like(&mut self) {
        if let Some((suite, test)) = self.capturing {
            let name = self.suites[suite].tests[test].name.clone();
            self.suites[suite].harness_like.insert(name);
        }
    }

    fn apply(&mut self, event: TestEvent) {
        match event {
            TestEvent::Suite {
                name,
                scope,
                executable,
            } => {
                let mut suite = Suite::new(name, scope);
                if let Some(target) = executable.and_then(|path| self.executables.get(&path)) {
                    suite.debug_scope.clone_from(target);
                }
                self.suites.push(suite);
            }
            TestEvent::Executable { path, scope } => {
                let full = self.executables.len() >= MAX_TESTS;
                match self.executables.entry(path) {
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        if entry.get().as_ref() != Some(&scope) {
                            entry.insert(None);
                        }
                    }
                    std::collections::btree_map::Entry::Vacant(entry) if !full => {
                        entry.insert(Some(scope));
                    }
                    _ => {}
                }
            }
            TestEvent::Planned(count) => self.suite().planned = Some(count),
            TestEvent::Started(name) => {
                self.test(&name);
            }
            TestEvent::Finished {
                name,
                outcome,
                location,
            } => {
                if let Some(index) = self.test(&name) {
                    let case = self.case(index);
                    case.state = TestState::Done(outcome);
                    case.location = case.location.take().or(location);
                }
            }
            // A heading before the captured output, or after its list.
            TestEvent::OutputEnd => self.suite().sections = true,
            TestEvent::OutputStart(name) => {
                let suite = self.suites.len().max(1) - 1;
                if let Some(position) = self.suite().opens(&name) {
                    self.open((suite, position));
                }
            }
            TestEvent::Panicked { location, .. } => {
                if let Some(index) = self.capturing {
                    self.case(index).location.get_or_insert(location);
                } else {
                    // Uncaptured test output can cut through another worker's result line.
                    // A thread name outside a captured block cannot establish result ownership.
                    self.suite().unattributed_panic = true;
                }
            }
            TestEvent::Summary(counts) => self.suite().reported = Some(counts),
        }
    }

    /// Keeps a line as captured output of the test being read.
    fn keep(&mut self, text: &str) {
        self.after_blank = text.trim().is_empty();
        if let Some(index) = self.capturing {
            let case = self.case(index);
            if case.output.len() < MAX_LINES_PER_TEST {
                case.output.push(text.to_owned());
            } else {
                case.dropped_lines += 1;
            }
        }
    }

    pub(super) fn set_command(&mut self, command: String) {
        self.command = command;
    }

    pub(super) fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }

    pub(crate) fn finish(&mut self, outcome: TaskOutcome) {
        self.restore();
        self.capturing = None;
        self.executables.clear();
        self.outcome = Some(outcome);
    }

    fn totals(&self) -> (TestCounts, usize) {
        self.suites.iter().map(Suite::counts).fold(
            (TestCounts::default(), 0),
            |(mut sum, running), (counts, more)| {
                sum.passed += counts.passed;
                sum.failed += counts.failed;
                sum.ignored += counts.ignored;
                (sum, running + more)
            },
        )
    }

    /// Positions of the failed tests, in output order.
    fn failed(&self) -> Vec<(usize, usize)> {
        (self.suites.iter().enumerate())
            .flat_map(|(index, suite)| {
                (suite.tests.iter().enumerate())
                    .filter(|(_, test)| test.state == TestState::Done(TestOutcome::Failed))
                    .map(move |(position, _)| (index, position))
            })
            .collect()
    }

    /// Positions of the tests the selected node stands for: one test, or
    /// every test of a suite. `None` for the run itself or no selection.
    fn selected_tests(&self) -> Option<Vec<(usize, usize)>> {
        let path = self.selected.as_deref().and_then(parse_node)?;
        let Some(suite) = self.suites.get(path.suite) else {
            return Some(Vec::new());
        };
        let positions = match path.test {
            Some(test) if test < suite.tests.len() => vec![(path.suite, test)],
            Some(_) => Vec::new(),
            None => (0..suite.tests.len())
                .map(|test| (path.suite, test))
                .collect(),
        };
        Some(positions)
    }

    /// What a rerun runs: the failed tests, or the tests selected in Test
    /// Results with the scope that runs only them. `Ok(None)` repeats the
    /// whole run.
    pub(crate) fn rerun(&self, failed: bool) -> Result<Option<Selection>, String> {
        let chosen = if failed {
            Some(self.failed())
                .filter(|tests| !tests.is_empty())
                .ok_or("no test failed in the last run")?
        } else {
            match self.selected_tests() {
                None => return Ok(None),
                Some(tests) if tests.is_empty() => {
                    return Err("the selection lists no tests".into());
                }
                Some(tests) => tests,
            }
        };
        self.isolate(&chosen).map(Some)
    }

    /// Resolves one result row to its test harness and exact test name.
    pub(super) fn debug_selection(&self) -> Result<(Scope, String), String> {
        let message = "select an individual test in Test Results";
        let path = self
            .selected
            .as_deref()
            .and_then(parse_node)
            .ok_or(message)?;
        let suite = self.suites.get(path.suite).ok_or(message)?;
        let case = suite.tests.get(path.test.ok_or(message)?).ok_or(message)?;
        let scope = suite.debug_scope.as_ref().ok_or(
            "this result has no Cargo test executable; open a unit or integration test in the editor",
        )?;
        Ok((scope.clone(), case.name.clone()))
    }

    /// The scope that reruns only the `chosen` tests. Tests of one suite
    /// rerun in that suite's scope. Exact batches share their planned
    /// target and never repeat a name. Otherwise the names select tests in
    /// every suite of the run, so that is safe only when the run finished
    /// every suite, which a successful exit shows, and no chosen name also
    /// belongs to a test that was not chosen.
    fn isolate(&self, chosen: &[(usize, usize)]) -> Result<Selection, String> {
        let mut seen = HashSet::new();
        let tests: Vec<String> = (chosen.iter())
            .map(|&(suite, test)| &self.suites[suite].tests[test].name)
            .filter(|name| seen.insert(name.as_str()))
            .cloned()
            .collect();
        if self.launch.batches_exact_tests() {
            return Ok(Selection {
                scope: self.launch.scope.clone(),
                tests,
            });
        }
        let one_suite = chosen
            .first()
            .map(|(suite, _)| *suite)
            .filter(|first| chosen.iter().all(|(suite, _)| suite == first));
        if let Some(suite) = one_suite
            && let Some(scope) = &self.suites[suite].scope
            && within(scope, &self.launch.scope)
        {
            return Ok(Selection {
                scope: scope.clone(),
                tests,
            });
        }
        if self.outcome != Some(TaskOutcome::Exited(0)) {
            return Err(format!(
                "cannot rerun only the chosen tests: the run did not finish every suite, so {} could also run in a suite that reported nothing",
                tests[0]
            ));
        }
        let chosen: HashSet<(usize, usize)> = chosen.iter().copied().collect();
        for (index, suite) in self.suites.iter().enumerate() {
            for name in &tests {
                if let Some(&position) = suite.index.get(name)
                    && !chosen.contains(&(index, position))
                {
                    return Err(format!(
                        "cannot rerun only the chosen tests: {name} in {} would run too",
                        suite.name
                    ));
                }
            }
        }
        Ok(Selection {
            scope: self.launch.scope.clone(),
            tests,
        })
    }

    /// The place of the test the node belongs to, or why there is none.
    pub(crate) fn location(&self, node: &str) -> Result<Location, String> {
        let path = parse_node(node).ok_or("select a test to open its source")?;
        let suite = self
            .suites
            .get(path.suite)
            .ok_or("select a test to open its source")?;
        let case = path
            .test
            .and_then(|test| suite.tests.get(test))
            .ok_or("select a test to open its source")?;
        self.case_location(suite, case)
            .cloned()
            .ok_or_else(|| format!("the test output names no source location for {}", case.name))
    }

    fn case_location<'a>(&'a self, suite: &Suite, case: &'a TestCase) -> Option<&'a Location> {
        if let Some(location) = &case.location {
            return Some(location);
        }
        match &self.launch.source {
            Some(SourceRunnable::Test(name, test))
                if name == &case.name
                    && case.state == TestState::Done(TestOutcome::Failed)
                    && suite.debug_scope.as_ref() == Some(&self.launch.scope) =>
            {
                Some(&test.declaration)
            }
            _ => None,
        }
    }

    pub(crate) fn toggle(&mut self, node: &str) {
        if !self.toggled.remove(node) {
            self.toggled.insert(node.to_owned());
        }
    }

    /// Whether a source test has no finished result in its requested target.
    pub(super) fn missing_source_result(&self) -> bool {
        !self.program
            && matches!(&self.launch.source, Some(SourceRunnable::Item(name) | SourceRunnable::Test(name, _)) if !self.suites.iter().any(|suite| {
                suite.debug_scope.as_ref() == Some(&self.launch.scope)
                    && suite.index.get(name).is_some_and(|&index| matches!(suite.tests[index].state, TestState::Done(_)))
            }))
    }

    fn summary(&self) -> String {
        let state = match &self.outcome {
            None => "running".to_owned(),
            Some(TaskOutcome::Exited(0)) if self.missing_source_result() => {
                "selected test has no confirmed result".into()
            }
            Some(TaskOutcome::Exited(0)) => "succeeded".to_owned(),
            Some(TaskOutcome::Exited(code)) => format!("failed (exit code {code})"),
            Some(TaskOutcome::Signalled(signal)) => format!("failed (signal {signal})"),
            Some(TaskOutcome::Cancelled) => "stopped".to_owned(),
        };
        if self.program {
            return format!("{}: {state} (see Build Output)", self.title);
        }
        if let Some(error) = &self.error {
            return format!("{}: {error}", self.title);
        }
        let (counts, running) = self.totals();
        let mut text = format!("{}: {state}; {}", self.title, counts_text(counts));
        if running > 0 {
            let word = if self.outcome.is_some() {
                "without a result"
            } else {
                "running"
            };
            text.push_str(&format!(", {running} {word}"));
        }
        if self.outcome.is_some() && self.suites.is_empty() {
            text.push_str("; no test results were recognized, see Build Output");
        }
        if self.dropped_tests > 0 {
            text.push_str(&format!("; {} more not listed", self.dropped_tests));
        }
        text
    }

    /// The tree of the run: a summary, then each suite with its tests. A test
    /// with a reported place or captured output is a folder whose first item
    /// opens that place.
    pub(crate) fn tree(&self, root: &Path) -> Vec<TreeNode> {
        let leaf = |id: String, label: String| TreeNode {
            status: None,
            kind: None,
            id,
            label,
            children: Vec::new(),
            is_folder: false,
            expanded: false,
        };
        let finished = self.outcome.is_some();
        let mut roots = vec![TreeNode {
            status: None,
            kind: None,
            id: "run".into(),
            label: self.summary(),
            children: vec![leaf("command".into(), self.command.clone())],
            is_folder: true,
            expanded: !self.toggled.contains("run"),
        }];
        for (index, suite) in self.suites.iter().enumerate() {
            let id = format!("suite:{index}");
            let (counts, _) = suite.counts();
            let mut label = format!("{}: {}", suite.name, counts_text(counts));
            let note = suite.note(finished);
            if !note.is_empty() {
                label.push_str(&format!(" ({note})"));
            }
            let tests = suite.tests.iter().enumerate().map(|(position, case)| {
                let id = format!("test:{index}:{position}");
                let state = match case.state {
                    TestState::Done(TestOutcome::Passed) => "passed",
                    TestState::Done(TestOutcome::Failed) => "FAILED",
                    TestState::Done(TestOutcome::Ignored) => "ignored",
                    TestState::Running if finished => "no result",
                    TestState::Running => "running",
                };
                let mut label = format!("{state}  {}", case.name);
                let mut children = Vec::new();
                if let Some(location) = self.case_location(suite, case) {
                    let file = location.file.strip_prefix(root).unwrap_or(&location.file);
                    let place = format!("{}:{}:{}", file.display(), location.line, location.column);
                    label.push_str(&format!("  {place}"));
                    children.push(leaf(format!("{id}:location"), format!("at {place}")));
                }
                children.extend(
                    (case.output.iter().enumerate())
                        .map(|(line, text)| leaf(format!("{id}:line:{line}"), text.clone())),
                );
                if case.dropped_lines > 0 {
                    children.push(leaf(
                        format!("{id}:dropped"),
                        format!("({} more lines not kept)", case.dropped_lines),
                    ));
                }
                let failed = case.state == TestState::Done(TestOutcome::Failed);
                TreeNode {
                    status: None,
                    kind: None,
                    expanded: failed != self.toggled.contains(&id),
                    is_folder: !children.is_empty(),
                    children,
                    id,
                    label,
                }
            });
            roots.push(TreeNode {
                status: None,
                kind: None,
                expanded: !self.toggled.contains(&id),
                id,
                label,
                children: tests.collect(),
                is_folder: true,
            });
        }
        roots
    }
}

/// A suite node, or a test node and its output lines.
struct NodePath {
    suite: usize,
    test: Option<usize>,
}

fn parse_node(node: &str) -> Option<NodePath> {
    if let Some(suite) = node.strip_prefix("suite:") {
        return Some(NodePath {
            suite: suite.parse().ok()?,
            test: None,
        });
    }
    let mut parts = node.strip_prefix("test:")?.split(':');
    Some(NodePath {
        suite: parts.next()?.parse().ok()?,
        test: Some(parts.next()?.parse().ok()?),
    })
}

/// Lists the active project's last test run.
pub(super) struct TestResultsView(pub(super) Rc<ProjectWorkspace>);

impl ViewProvider for TestResultsView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let session = &state.active;
        let result = session.program_result.as_ref().or(session.tests.as_ref());
        let (roots, selected) = match (result, &session.current) {
            (Some(run), Some(session)) => (run.tree(&session.project.root), run.selected.clone()),
            _ => (Vec::new(), None),
        };
        ViewContent::Tree(TreeModel {
            roots,
            selected,
            empty_hint: "Test a project to see the result of each test here.".into(),
            ..TreeModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut state = self.0.state.borrow_mut();
        let session = &mut state.active;
        let Some(run) = session.program_result.as_mut().or(session.tests.as_mut()) else {
            return Ok(());
        };
        match event {
            ViewEvent::TreeSelect(node) => run.selected = Some(node),
            ViewEvent::TreeToggle(node) => {
                run.toggle(&node);
                run.selected = Some(node);
            }
            ViewEvent::TreeActivate(node) => {
                let location = run.location(&node);
                run.selected = Some(node);
                drop(state);
                let location = location.map_err(CommandError::Failed)?;
                let point = TextPoint::new(location.line, location.column);
                retrowork_editor::open_source(cx.shell, &location.file, point);
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(scope: Scope) -> crate::actions::Launch {
        crate::actions::Launch {
            scope,
            arguments: Vec::new(),
            base: Vec::new(),
            run: None,
            source: None,
            selected_tests: None,
        }
    }

    fn run() -> TestRun {
        TestRun::new(
            1,
            "Test app".into(),
            "tool test".into(),
            launch(Scope::Project),
        )
    }

    fn finished(name: &str, outcome: TestOutcome) -> TestEvent {
        TestEvent::Finished {
            name: name.into(),
            outcome,
            location: None,
        }
    }

    fn suite(name: &str) -> TestEvent {
        TestEvent::Suite {
            executable: None,
            name: name.into(),
            scope: None,
        }
    }

    fn place(line: usize) -> Location {
        Location {
            file: PathBuf::from("/work/src/lib.rs"),
            line,
            column: 5,
        }
    }

    fn output(text: &str) -> Interpretation {
        Interpretation::Line {
            text: text.into(),
            tone: Tone::Normal,
        }
    }

    /// Reads a line that stands only for `event`.
    fn event(run: &mut TestRun, event: TestEvent) {
        run.read(&[Interpretation::Test(event)]);
    }

    /// Reads a plain output line.
    fn text(run: &mut TestRun, text: &str) {
        run.read(&[output(text)]);
    }

    /// Reads an output line that also means `event`.
    fn both(run: &mut TestRun, text: &str, event: TestEvent) {
        run.read(&[output(text), Interpretation::Test(event)]);
    }

    fn labels(nodes: &[TreeNode]) -> Vec<String> {
        nodes
            .iter()
            .flat_map(|node| std::iter::once(node.label.clone()).chain(labels(&node.children)))
            .collect()
    }

    #[test]
    fn results_output_and_places_are_kept_per_suite() {
        let mut run = run();
        event(&mut run, suite("unit"));
        event(&mut run, TestEvent::Planned(3));
        event(&mut run, finished("a", TestOutcome::Passed));
        event(&mut run, finished("b", TestOutcome::Failed));
        event(&mut run, finished("c", TestOutcome::Ignored));
        text(&mut run, "not captured");
        both(&mut run, "failures:", TestEvent::OutputEnd);
        event(&mut run, TestEvent::OutputStart("b".into()));
        text(&mut run, "thread 'b' panicked");
        event(
            &mut run,
            TestEvent::Panicked {
                test: "b".into(),
                location: place(7),
            },
        );
        both(&mut run, "failures:", TestEvent::OutputEnd);
        text(&mut run, "    b");
        event(
            &mut run,
            TestEvent::Summary(TestCounts {
                passed: 1,
                failed: 1,
                ignored: 1,
            }),
        );
        event(&mut run, suite("doc"));
        event(
            &mut run,
            TestEvent::Finished {
                name: "doc a".into(),
                outcome: TestOutcome::Passed,
                location: Some(place(3)),
            },
        );
        run.finish(TaskOutcome::Exited(101));
        assert_eq!(run.failed(), [(0, 1)]);
        assert_eq!(run.location("test:0:1").unwrap(), place(7));
        assert_eq!(run.location("test:1:0:location").unwrap(), place(3));
        assert_eq!(run.location("test:0:1:line:0").unwrap(), place(7));
        assert!(run.location("test:0:0").unwrap_err().contains("for a"));
        assert!(run.location("suite:0").is_err());
        assert!(run.location("run").is_err());
        assert_eq!(
            labels(&run.tree(Path::new("/work"))),
            [
                "Test app: failed (exit code 101); 2 passed, 1 failed, 1 ignored",
                "tool test",
                "unit: 1 passed, 1 failed, 1 ignored",
                "passed  a",
                "FAILED  b  src/lib.rs:7:5",
                "at src/lib.rs:7:5",
                "thread 'b' panicked",
                "ignored  c",
                "doc: 1 passed, 0 failed, 0 ignored",
                "passed  doc a  src/lib.rs:3:5",
                "at src/lib.rs:3:5",
            ]
        );
    }

    #[test]
    fn captured_blocks_end_at_their_boundaries_and_keep_harness_like_text() {
        let summary = |passed, failed| {
            TestEvent::Summary(TestCounts {
                passed,
                failed,
                ignored: 0,
            })
        };
        let mut run = run();
        event(&mut run, suite("unit"));
        both(&mut run, "running 2 tests", TestEvent::Planned(2));
        both(
            &mut run,
            "test a ... FAILED",
            finished("a", TestOutcome::Failed),
        );
        both(
            &mut run,
            "test b ... FAILED",
            finished("b", TestOutcome::Failed),
        );
        text(&mut run, "");
        both(&mut run, "failures:", TestEvent::OutputEnd);
        text(&mut run, "");
        both(
            &mut run,
            "---- a stdout ----",
            TestEvent::OutputStart("a".into()),
        );
        text(&mut run, "a says hi");
        // Lines a test printed that look like the harness's own.
        both(
            &mut run,
            "test other ... ok",
            finished("other", TestOutcome::Passed),
        );
        both(&mut run, "running 3 tests", TestEvent::Planned(3));
        text(&mut run, "");
        both(
            &mut run,
            "---- phantom stdout ----",
            TestEvent::OutputStart("phantom".into()),
        );
        text(&mut run, "");
        both(&mut run, "failures:", TestEvent::OutputEnd);
        both(
            &mut run,
            "test result: ok. 9 passed; 0 failed",
            summary(9, 0),
        );
        both(
            &mut run,
            "     Running tests/other.rs (target/debug/deps/other-1)",
            suite("other"),
        );
        both(
            &mut run,
            "thread 'a' panicked at src/lib.rs:7:5:",
            TestEvent::Panicked {
                test: "a".into(),
                location: place(7),
            },
        );
        text(&mut run, "");
        both(
            &mut run,
            "---- b stdout ----",
            TestEvent::OutputStart("b".into()),
        );
        text(&mut run, "b output");
        text(&mut run, "");
        both(&mut run, "failures:", TestEvent::OutputEnd);
        text(&mut run, "    a");
        text(&mut run, "    b");
        text(&mut run, "");
        both(
            &mut run,
            "test result: FAILED. 0 passed; 2 failed",
            summary(0, 2),
        );
        run.finish(TaskOutcome::Exited(101));
        assert_eq!(
            labels(&run.tree(Path::new("/work"))),
            [
                "Test app: failed (exit code 101); 0 passed, 2 failed, 0 ignored",
                "tool test",
                "unit: 0 passed, 2 failed, 0 ignored (output of a has lines that look like harness output, kept as output)",
                "FAILED  a  src/lib.rs:7:5",
                "at src/lib.rs:7:5",
                "a says hi",
                "test other ... ok",
                "running 3 tests",
                "",
                "---- phantom stdout ----",
                "",
                "failures:",
                "test result: ok. 9 passed; 0 failed",
                "     Running tests/other.rs (target/debug/deps/other-1)",
                "thread 'a' panicked at src/lib.rs:7:5:",
                "",
                "FAILED  b",
                "b output",
                "",
            ]
        );
        assert_eq!(run.suites.len(), 1);
        assert_eq!(run.suites[0].planned, Some(2));
        assert_eq!(
            run.suites[0].reported,
            Some(TestCounts {
                failed: 2,
                ..TestCounts::default()
            })
        );
    }

    #[test]
    fn a_header_opens_a_block_only_for_a_finished_test_after_a_heading() {
        let mut run = run();
        event(&mut run, suite("unit"));
        // Before the heading, and for a test without a result, a header is
        // the program's own text.
        both(
            &mut run,
            "---- early stdout ----",
            TestEvent::OutputStart("a".into()),
        );
        event(&mut run, TestEvent::Started("slow".into()));
        both(
            &mut run,
            "test a ... FAILED",
            finished("a", TestOutcome::Failed),
        );
        both(&mut run, "failures:", TestEvent::OutputEnd);
        event(&mut run, TestEvent::OutputStart("slow".into()));
        text(&mut run, "not captured");
        event(&mut run, TestEvent::OutputStart("a".into()));
        text(&mut run, "first");
        // Inside a block a header counts only after a blank line, and a
        // test's block opens once.
        both(
            &mut run,
            "---- a stdout ----",
            TestEvent::OutputStart("a".into()),
        );
        text(&mut run, "");
        both(
            &mut run,
            "---- a stdout ----",
            TestEvent::OutputStart("a".into()),
        );
        both(&mut run, "failures:", TestEvent::OutputEnd);
        text(&mut run, "    a");
        // The run ends while the end is held: the held lines are output.
        run.finish(TaskOutcome::Cancelled);
        // Rows: `slow`, then `a`.
        assert_eq!(
            run.suites[0].tests[1].output,
            [
                "first",
                "---- a stdout ----",
                "",
                "---- a stdout ----",
                "failures:",
                "    a"
            ]
        );
        assert!(run.suites[0].tests[0].output.is_empty());
        assert_eq!(run.suites[0].harness_like, BTreeSet::from(["a".to_owned()]));
    }

    /// A suite of `count` passed tests `t0`, `t1`, … whose harness is
    /// listing captured output, with the block of `t0` open and holding
    /// `printed`.
    fn listing(count: usize) -> TestRun {
        let mut run = run();
        event(&mut run, suite("unit"));
        for test in 0..count {
            event(&mut run, finished(&format!("t{test}"), TestOutcome::Passed));
        }
        both(&mut run, "successes:", TestEvent::OutputEnd);
        both(
            &mut run,
            "---- t0 stdout ----",
            TestEvent::OutputStart("t0".into()),
        );
        text(&mut run, "printed");
        run
    }

    #[test]
    fn a_name_list_longer_than_the_line_limit_still_ends_the_block() {
        let count = MAX_LINES_PER_TEST + 10;
        let mut run = listing(count);
        text(&mut run, "");
        both(&mut run, "successes:", TestEvent::OutputEnd);
        for test in 0..count {
            text(&mut run, &format!("    t{test}"));
        }
        text(&mut run, "");
        let passed = TestCounts {
            passed: count,
            ..TestCounts::default()
        };
        both(&mut run, "test result: ok.", TestEvent::Summary(passed));
        event(&mut run, suite("second"));
        both(&mut run, "running 1 test", TestEvent::Planned(1));
        both(
            &mut run,
            "test x ... ok",
            finished("x", TestOutcome::Passed),
        );
        event(
            &mut run,
            TestEvent::Summary(TestCounts {
                passed: 1,
                ..TestCounts::default()
            }),
        );
        run.finish(TaskOutcome::Exited(0));

        let first = &run.suites[0];
        assert_eq!(first.tests[0].output, ["printed", ""]);
        assert_eq!(first.tests[0].dropped_lines, 0);
        assert!(first.harness_like.is_empty());
        assert_eq!(first.reported, Some(passed));
        assert_eq!(first.note(true), "");
        assert_eq!(run.suites.len(), 2);
        let second = &run.suites[1];
        assert_eq!(second.name, "second");
        assert_eq!(second.tests.len(), 1);
        assert_eq!(
            second.counts().0,
            TestCounts {
                passed: 1,
                ..TestCounts::default()
            }
        );
        assert_eq!(second.note(true), "");
    }

    #[test]
    fn a_long_held_end_that_is_not_a_list_stays_bounded_output() {
        let count = MAX_LINES_PER_TEST + 5;
        let mut run = listing(count);
        let mut printed = vec!["printed".to_owned(), "successes:".to_owned()];
        both(&mut run, "successes:", TestEvent::OutputEnd);
        for test in 0..count {
            let line = format!("    t{test}");
            text(&mut run, &line);
            printed.push(line);
        }
        // An ordinary line shows the test printed all of it.
        text(&mut run, "not a name");
        printed.push("not a name".into());
        text(&mut run, "still t0");
        printed.push("still t0".into());

        assert_eq!(run.capturing, Some((0, 0)));
        let case = &run.suites[0].tests[0];
        assert_eq!(case.output, printed[..MAX_LINES_PER_TEST]);
        assert_eq!(case.dropped_lines, printed.len() - MAX_LINES_PER_TEST);
        assert_eq!(
            run.suites[0].harness_like,
            BTreeSet::from(["t0".to_owned()])
        );
    }

    #[test]
    fn shown_successes_and_failures_follow_each_other() {
        let mut run = run();
        event(&mut run, suite("unit"));
        event(&mut run, finished("good", TestOutcome::Passed));
        event(&mut run, finished("bad", TestOutcome::Failed));
        both(&mut run, "successes:", TestEvent::OutputEnd);
        event(&mut run, TestEvent::OutputStart("good".into()));
        text(&mut run, "printed");
        text(&mut run, "");
        both(&mut run, "successes:", TestEvent::OutputEnd);
        text(&mut run, "    good");
        text(&mut run, "");
        both(&mut run, "failures:", TestEvent::OutputEnd);
        text(&mut run, "");
        event(&mut run, TestEvent::OutputStart("bad".into()));
        text(&mut run, "panicked");
        text(&mut run, "");
        both(&mut run, "failures:", TestEvent::OutputEnd);
        text(&mut run, "    bad");
        text(&mut run, "");
        event(
            &mut run,
            TestEvent::Summary(TestCounts {
                passed: 1,
                failed: 1,
                ignored: 0,
            }),
        );
        text(&mut run, "error: test failed");
        assert_eq!(run.suites[0].tests[0].output, ["printed", ""]);
        assert_eq!(run.suites[0].tests[1].output, ["panicked", ""]);
        assert!(run.suites[0].harness_like.is_empty());
        assert_eq!(run.capturing, None);
    }

    #[test]
    fn debug_selection_requires_one_test_from_a_known_harness() {
        let mut run = run();
        let scope = Scope::Target {
            unit: "pkg".into(),
            target: "lib:pkg".into(),
        };
        event(
            &mut run,
            TestEvent::Suite {
                executable: None,
                name: "unit".into(),
                scope: Some(scope.clone()),
            },
        );
        event(&mut run, finished("tests::sample", TestOutcome::Ignored));
        event(
            &mut run,
            TestEvent::Suite {
                executable: None,
                name: "doc tests".into(),
                scope: None,
            },
        );
        event(
            &mut run,
            finished("src/lib.rs - sample (line 1)", TestOutcome::Passed),
        );

        run.selected = Some("suite:0".into());
        assert!(run.debug_selection().is_err());
        run.selected = Some("test:0:0".into());
        assert_eq!(run.debug_selection(), Ok((scope, "tests::sample".into())));
        run.selected = Some("test:1:0".into());
        assert!(
            run.debug_selection()
                .unwrap_err()
                .contains("no Cargo test executable")
        );
    }

    #[test]
    fn selection_names_one_test_or_a_whole_suite() {
        let mut run = run();
        event(&mut run, suite("unit"));
        event(&mut run, finished("a", TestOutcome::Passed));
        event(&mut run, finished("b", TestOutcome::Passed));
        for (node, positions) in [
            (None, None),
            (Some("run"), None),
            (Some("suite:0"), Some(&[(0, 0), (0, 1)][..])),
            (Some("test:0:1"), Some(&[(0, 1)])),
            (Some("test:0:1:line:0"), Some(&[(0, 1)])),
            (Some("test:0:9"), Some(&[])),
            (Some("suite:4"), Some(&[])),
        ] {
            run.selected = node.map(str::to_owned);
            assert_eq!(
                run.selected_tests(),
                positions.map(<[_]>::to_vec),
                "{node:?}"
            );
        }
        run.selected = Some("test:0:9".into());
        assert_eq!(run.rerun(false), Err("the selection lists no tests".into()));
        run.selected = None;
        assert_eq!(run.rerun(false), Ok(None));
        assert_eq!(
            run.rerun(true),
            Err("no test failed in the last run".into())
        );
    }

    #[test]
    fn reruns_choose_the_scope_that_runs_only_the_chosen_tests() {
        let target = |name: &str| Scope::Target {
            unit: "app".into(),
            target: format!("test:{name}"),
        };
        let mut run = run();
        for name in ["first", "second"] {
            event(
                &mut run,
                TestEvent::Suite {
                    executable: None,
                    name: name.into(),
                    scope: Some(target(name)),
                },
            );
            event(&mut run, finished("smoke", TestOutcome::Failed));
        }
        event(&mut run, suite("doc"));
        event(&mut run, finished("smoke", TestOutcome::Passed));
        event(&mut run, finished("doc only", TestOutcome::Passed));
        // Only a run that finished every suite lets names stand for tests.
        run.finish(TaskOutcome::Exited(0));
        let selection = |run: &TestRun| run.rerun(false);

        // One suite with its own scope reruns there.
        run.selected = Some("test:1:0".into());
        assert_eq!(
            selection(&run),
            Ok(Some(Selection {
                scope: target("second"),
                tests: vec!["smoke".into()],
            }))
        );
        // A suite without a scope keeps the run's scope, so its names must
        // not select other tests.
        run.selected = Some("test:2:0".into());
        assert_eq!(
            selection(&run),
            Err("cannot rerun only the chosen tests: smoke in first would run too".into())
        );
        run.selected = Some("test:2:1".into());
        assert_eq!(
            selection(&run),
            Ok(Some(Selection {
                scope: Scope::Project,
                tests: vec!["doc only".into()],
            }))
        );
        // Failures of several suites share a name with a passed test.
        assert!(
            run.rerun(true)
                .unwrap_err()
                .contains("smoke in doc would run too")
        );

        // A suite scope outside the run's scope never widens it.
        let mut narrow = TestRun::new(
            2,
            "Test core".into(),
            String::new(),
            launch(Scope::Unit("core".into())),
        );
        event(
            &mut narrow,
            TestEvent::Suite {
                executable: None,
                name: "elsewhere".into(),
                scope: Some(target("first")),
            },
        );
        event(&mut narrow, finished("alone", TestOutcome::Failed));
        narrow.finish(TaskOutcome::Exited(0));
        assert_eq!(
            narrow.rerun(true),
            Ok(Some(Selection {
                scope: Scope::Unit("core".into()),
                tests: vec!["alone".into()],
            }))
        );
        assert!(within(&target("x"), &Scope::Unit("app".into())));
        assert!(!within(&Scope::Project, &Scope::Unit("app".into())));
        assert!(within(&target("x"), &target("x")));
    }

    #[test]
    fn reruns_after_an_unfinished_run_refuse_what_no_suite_scope_isolates() {
        let unfinished = "cannot rerun only the chosen tests: the run did not finish every suite, so smoke could also run in a suite that reported nothing";
        let scoped = Scope::Target {
            unit: "alpha".into(),
            target: "test:first".into(),
        };
        let partial = |outcome: TaskOutcome, smoke: TestOutcome| {
            let mut run = run();
            // A suite whose target is ambiguous; another with the same test
            // was never reached.
            event(&mut run, suite("tests/checks.rs (checks)"));
            event(&mut run, finished("smoke", smoke));
            run.finish(outcome);
            run.selected = Some("test:0:0".into());
            run
        };
        for outcome in [TaskOutcome::Exited(101), TaskOutcome::Cancelled] {
            let run = partial(outcome, TestOutcome::Failed);
            assert_eq!(run.rerun(true), Err(unfinished.into()));
            assert_eq!(run.rerun(false), Err(unfinished.into()));
        }
        assert_eq!(
            partial(TaskOutcome::Exited(0), TestOutcome::Passed).rerun(false),
            Ok(Some(Selection {
                scope: Scope::Project,
                tests: vec!["smoke".into()],
            }))
        );
        // A suite with its own target still reruns there after a failure.
        let mut run = run();
        event(
            &mut run,
            TestEvent::Suite {
                executable: None,
                name: "tests/first.rs (first)".into(),
                scope: Some(scoped.clone()),
            },
        );
        event(&mut run, finished("smoke", TestOutcome::Failed));
        run.finish(TaskOutcome::Exited(101));
        assert_eq!(
            run.rerun(true),
            Ok(Some(Selection {
                scope: scoped,
                tests: vec!["smoke".into()],
            }))
        );
    }

    #[test]
    fn a_source_test_needs_a_result_from_its_own_target() {
        let target = Scope::Target {
            unit: "app".into(),
            target: "lib:app".into(),
        };
        let mut launch = launch(target.clone());
        launch.source = Some(SourceRunnable::Item("same_case".into()));
        let mut run = TestRun::new(1, "Test app".into(), String::new(), launch);
        run.apply(TestEvent::Suite {
            name: "other target".into(),
            executable: None,
            scope: Some(Scope::Target {
                unit: "app".into(),
                target: "test:other".into(),
            }),
        });
        run.apply(finished("same_case", TestOutcome::Passed));
        run.finish(TaskOutcome::Exited(0));
        assert!(
            run.summary()
                .contains("selected test has no confirmed result")
        );
        run.apply(TestEvent::Suite {
            name: "unit".into(),
            executable: None,
            scope: Some(target),
        });
        run.apply(finished("same_case", TestOutcome::Passed));
        assert!(!run.missing_source_result());
    }

    #[test]
    fn unrecognized_and_incomplete_output_is_reported_as_such() {
        let mut run = run();
        event(&mut run, suite("custom harness"));
        event(&mut run, suite("miscounted"));
        event(&mut run, TestEvent::Planned(2));
        event(&mut run, finished("a", TestOutcome::Passed));
        event(
            &mut run,
            TestEvent::Summary(TestCounts {
                passed: 2,
                ..TestCounts::default()
            }),
        );
        event(&mut run, suite("cut short"));
        event(&mut run, TestEvent::Planned(3));
        event(&mut run, finished("x", TestOutcome::Passed));
        event(&mut run, TestEvent::Started("y".into()));
        let running = labels(&run.tree(Path::new("/")));
        assert_eq!(
            running[0],
            "Test app: running; 2 passed, 0 failed, 0 ignored, 1 running"
        );
        assert!(running.contains(&"custom harness: 0 passed, 0 failed, 0 ignored".to_owned()));
        assert!(running.contains(&"running  y".to_owned()));
        run.finish(TaskOutcome::Cancelled);
        let stopped = labels(&run.tree(Path::new("/")));
        assert_eq!(
            stopped,
            [
                "Test app: stopped; 2 passed, 0 failed, 0 ignored, 1 without a result",
                "tool test",
                "custom harness: 0 passed, 0 failed, 0 ignored (output not recognized as test results; see Build Output)",
                "miscounted: 1 passed, 0 failed, 0 ignored (the suite reported 2 passed, 0 failed, 0 ignored; 1 recognized)",
                "passed  a",
                "cut short: 1 passed, 0 failed, 0 ignored (3 announced, 1 finished)",
                "passed  x",
                "no result  y",
            ]
        );
        let mut empty = TestRun::new(2, "Test x".into(), String::new(), launch(Scope::Project));
        empty.finish(TaskOutcome::Signalled(9));
        assert_eq!(
            labels(&empty.tree(Path::new("/")))[0],
            "Test x: failed (signal 9); 0 passed, 0 failed, 0 ignored; no test results were recognized, see Build Output"
        );
        event(&mut empty, TestEvent::Started("only".into()));
        assert_eq!(
            labels(&empty.tree(Path::new("/")))[2],
            "tests: 0 passed, 0 failed, 0 ignored (1 without a result)"
        );
        empty.finish(TaskOutcome::Exited(0));
        assert!(labels(&empty.tree(Path::new("/")))[0].starts_with("Test x: succeeded;"));
    }

    #[test]
    fn tests_and_output_lines_are_bounded() {
        let target = Scope::Target {
            unit: "app".into(),
            target: "lib:app".into(),
        };
        let mut run = run();
        event(
            &mut run,
            TestEvent::Suite {
                executable: None,
                name: "unit".into(),
                scope: Some(target.clone()),
            },
        );
        event(&mut run, finished("loud", TestOutcome::Passed));
        event(&mut run, TestEvent::OutputEnd);
        event(&mut run, TestEvent::OutputStart("loud".into()));
        for line in 0..MAX_LINES_PER_TEST + 3 {
            text(&mut run, &line.to_string());
        }
        event(&mut run, TestEvent::OutputEnd);
        text(&mut run, "    loud");
        event(&mut run, TestEvent::Summary(TestCounts::default()));
        let tree = run.tree(Path::new("/"));
        let loud = &tree[1].children[0];
        assert_eq!(loud.children.len(), MAX_LINES_PER_TEST + 1);
        assert_eq!(
            loud.children.last().unwrap().label,
            "(3 more lines not kept)"
        );
        for test in 1..MAX_TESTS + 2 {
            event(&mut run, finished(&test.to_string(), TestOutcome::Passed));
        }
        assert!(
            run.tree(Path::new("/"))[0]
                .label
                .ends_with("; 2 more not listed")
        );
        // A repeated name finds its row, also once no more rows are kept.
        assert_eq!(run.test("1"), Some((0, 1)));
        assert_eq!(run.test("loud"), Some((0, 0)));
        assert_eq!(run.kept, MAX_TESTS);
        assert_eq!(run.dropped_tests, 2);
        // Selecting the full suite names every test once, in order.
        run.selected = Some("suite:0".into());
        let selection = run.rerun(false).unwrap().unwrap();
        let mut names = vec!["loud".to_owned()];
        names.extend((1..MAX_TESTS).map(|test| test.to_string()));
        assert_eq!(
            selection,
            Selection {
                scope: target,
                tests: names
            }
        );
    }

    #[test]
    fn failed_tests_start_expanded_and_toggle() {
        let mut run = run();
        event(&mut run, finished("ok", TestOutcome::Passed));
        event(&mut run, finished("bad", TestOutcome::Failed));
        event(&mut run, TestEvent::OutputEnd);
        event(&mut run, TestEvent::OutputStart("ok".into()));
        text(&mut run, "printed");
        text(&mut run, "");
        event(&mut run, TestEvent::OutputStart("bad".into()));
        text(&mut run, "panicked");
        let expanded = |run: &TestRun| -> Vec<bool> {
            run.tree(Path::new("/"))[1]
                .children
                .iter()
                .map(|node| node.expanded)
                .collect()
        };
        assert_eq!(expanded(&run), [false, true]);
        run.toggle("test:0:0");
        run.toggle("test:0:1");
        assert_eq!(expanded(&run), [true, false]);
        run.toggle("test:0:1");
        assert_eq!(expanded(&run), [true, true]);
    }
}
