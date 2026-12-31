//! Results of the last test run, assembled from the provider's test events,
//! and the Test Results view that lists them beside what the tests printed.

use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashMap, HashSet},
};

use retrowork_platform::{Followed, RowAction, RunState};

use super::*;
use crate::{
    Location, Project, ProjectProvider, Scope, SourceRunnable,
    languages::FindTest,
    model::{TestCounts, TestEvent, TestOutcome},
    module_tests::MAX_TESTS,
    window::actions::{Launch, Settings},
};

/// Captured output lines kept per test, which are its last ones.
const MAX_LINES_PER_TEST: usize = 1_000;
/// The most characters of the reason for a failure in a row.
const MAX_REASON: usize = 200;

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
    /// The first line that the test printed about its failure.
    reason: Option<String>,
    output: TextLog,
}

impl TestCase {
    /// The state in a run that is still going on, or not.
    fn state(&self, is_over: bool) -> RunState {
        match self.state {
            TestState::Running if is_over => RunState::Unfinished,
            TestState::Running => RunState::Running,
            TestState::Done(TestOutcome::Passed) => RunState::Passed,
            TestState::Done(TestOutcome::Failed) => RunState::Failed,
            TestState::Done(TestOutcome::Ignored) => RunState::Ignored,
        }
    }
}

#[derive(Debug)]
struct Suite {
    name: String,
    /// More about it, such as the file of its tests.
    detail: String,
    /// Runs only this suite, when the provider named one.
    scope: Option<Scope>,
    planned: Option<usize>,
    reported: Option<TestCounts>,
    /// Whether a run of it has announced tests and not told its end.
    awaits_end: bool,
    /// Whether an earlier run of it never did.
    lacks_end: bool,
    tests: Vec<TestCase>,
    /// Position of each test in `tests`, by name.
    index: HashMap<String, usize>,
    /// How long it took, when the tool told.
    time: Option<Duration>,
    /// The tests in the order of their rows, until one has another state.
    rows: OnceCell<Vec<usize>>,
}

impl Suite {
    fn new(name: String, detail: String, scope: Option<Scope>) -> Self {
        Self {
            name,
            detail,
            scope,
            planned: None,
            reported: None,
            awaits_end: false,
            lacks_end: false,
            tests: Vec::new(),
            index: HashMap::new(),
            time: None,
            rows: OnceCell::new(),
        }
    }

    /// Notes how many tests a run of the suite announces.
    fn plan(&mut self, count: usize) {
        *self.planned.get_or_insert(0) += count;
        self.awaits_end = true;
    }

    /// Notes what the suite says about itself at the end of a run of its tests.
    fn report(&mut self, counts: TestCounts, time: Option<Duration>) {
        self.awaits_end = false;
        self.reported = Some(sum(self.reported.unwrap_or_default(), counts));
        self.time = self
            .time
            .into_iter()
            .chain(time)
            .reduce(|sum, time| sum + time);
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

    /// How many tests it has announced, if a run of it did not get to its end.
    /// That is a success for the tool when a test has ended the program with one.
    fn announced(&self) -> Option<usize> {
        self.planned.filter(|_| self.awaits_end || self.lacks_end)
    }

    /// How many announced tests have no result because their run was cut off.
    fn cut_off(&self) -> usize {
        (self.announced()).map_or(0, |announced| announced.saturating_sub(self.finished()))
    }

    /// How many of its tests have a result.
    fn finished(&self) -> usize {
        self.tests.len() - self.counts().1
    }

    /// The tests in the order of their rows: what needs a look first, then the
    /// others by name.
    fn rows(&self) -> &[usize] {
        self.rows.get_or_init(|| {
            let mut rows: Vec<usize> = (0..self.tests.len()).collect();
            let key = |row: &usize| {
                let test = &self.tests[*row];
                let rank = match test.state {
                    TestState::Done(TestOutcome::Failed) => 0,
                    TestState::Running => 1,
                    TestState::Done(_) => 2,
                };
                (rank, &test.name)
            };
            rows.sort_by(|a, b| key(a).cmp(&key(b)));
            rows
        })
    }

    /// Whether there is something to tell about it. Many targets have no tests.
    fn has_tests(&self) -> bool {
        !self.tests.is_empty()
            || self.planned.is_some_and(|planned| planned > 0)
            || self
                .reported
                .is_some_and(|reported| reported != TestCounts::default())
    }

    /// Says where the results of a suite that is over may be incomplete or wrong.
    /// Empty when they match what the suite reported.
    fn note(&self) -> String {
        let (counts, running) = self.counts();
        let recognized = self.finished();
        if self.planned.is_none() && self.reported.is_none() && self.tests.is_empty() {
            return "output not recognized as test results".into();
        }
        if let Some(announced) = self.announced()
            && announced != recognized
        {
            return format!("{announced} announced, {recognized} finished");
        }
        if let Some(reported) = self.reported
            && reported != counts
        {
            let reported = counts_text(reported);
            return format!("the suite reported {reported}; {recognized} recognized");
        }
        match running {
            0 => String::new(),
            _ => format!("{running} without a result"),
        }
    }
}

/// Whether every test `inner` runs is also run by `outer`.
fn within(inner: &Scope, outer: &Scope) -> bool {
    match (outer, inner) {
        (Scope::Project, _) => true,
        (_, Scope::Project) => false,
        (Scope::Target { .. }, _) => outer == inner,
        _ => (inner.units().iter()).all(|unit| outer.units().contains(unit)),
    }
}

/// What a rerun runs again.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Again {
    /// Everything, as it ran.
    Run,
    /// A part of the scope, with the arguments of the run.
    Part(Scope),
    /// Chosen tests, in the scope that runs only them.
    Tests(Scope, Vec<String>),
}

fn sum(one: TestCounts, other: TestCounts) -> TestCounts {
    TestCounts {
        passed: one.passed + other.passed,
        failed: one.failed + other.failed,
        ignored: one.ignored + other.ignored,
    }
}

/// The counts in words, the failures first.
fn counts_text(counts: TestCounts) -> String {
    let counts = [
        (counts.failed, "failed"),
        (counts.passed, "passed"),
        (counts.ignored, "ignored"),
    ];
    let words = counts.into_iter().filter(|(count, _)| *count > 0);
    let words: Vec<_> = words
        .map(|(count, word)| format!("{count} {word}"))
        .collect();
    if words.is_empty() {
        "no tests".into()
    } else {
        words.join(", ")
    }
}

/// `time` as it is read at a glance.
fn time_text(time: Duration) -> String {
    let seconds = time.as_secs_f64();
    if seconds < 1. {
        format!("{seconds:.2} s")
    } else if seconds < 60. {
        format!("{seconds:.1} s")
    } else {
        format!("{} min {} s", time.as_secs() / 60, time.as_secs() % 60)
    }
}

/// How the tests of a project ended when they ran last, whatever the last run
/// was.
#[derive(Default)]
struct Outcomes {
    targets: Vec<(Scope, HashMap<String, TestOutcome>)>,
    /// Grows with each test that ends.
    revision: u64,
}

impl Outcomes {
    fn remember(&mut self, target: &Scope, name: String, outcome: TestOutcome) {
        let known = self.targets.iter().position(|(scope, _)| scope == target);
        let index = known.unwrap_or_else(|| {
            self.targets.push((target.clone(), HashMap::new()));
            self.targets.len() - 1
        });
        self.targets[index].1.insert(name, outcome);
        self.revision += 1;
    }

    fn get(&self, target: &Scope, name: &str) -> Option<TestOutcome> {
        let (_, tests) = self.targets.iter().find(|(scope, _)| scope == target)?;
        tests.get(name).copied()
    }
}

/// The last test run of one project: what ran and every result its output
/// reported. Lines and tests beyond the limits are counted, not kept.
pub(crate) struct TestRun {
    /// The task that produces this run's events.
    pub(crate) generation: u64,
    /// What the run launched, so a rerun runs the same tests in the same
    /// project whatever is selected now.
    pub(crate) launch: Launch,
    /// The configurations that the run used.
    pub(super) settings: Settings,
    title: String,
    error: Option<String>,
    suites: Vec<Suite>,
    /// How each test ended, also in earlier runs.
    outcomes: Outcomes,
    /// Tests kept in all suites, at most [`MAX_TESTS`].
    kept: usize,
    /// How the run ended and how long it took.
    ended: Option<(TaskOutcome, Duration)>,
    /// Whether the tool said that a run with failed tests left out no suite.
    all_ran: bool,
    dropped_tests: usize,
    /// The row that the user chose.
    pub(crate) selected: Option<String>,
    /// The suites that the user opened or closed.
    opened: BTreeMap<usize, bool>,
    /// Whether the user looks for a row, also in what is closed.
    is_searched: bool,
}

impl TestRun {
    pub(crate) fn new(generation: u64, title: String, launch: Launch, settings: Settings) -> Self {
        Self {
            generation,
            launch,
            settings,
            title,
            error: None,
            suites: Vec::new(),
            outcomes: Outcomes::default(),
            kept: 0,
            ended: None,
            all_ran: false,
            dropped_tests: 0,
            selected: None,
            opened: BTreeMap::new(),
            is_searched: false,
        }
    }

    /// Takes over how the tests ended that this run may not have.
    pub(crate) fn follow(&mut self, earlier: Option<Self>) {
        self.outcomes = earlier.map(|run| run.outcomes).unwrap_or_default();
    }

    fn suite(&mut self) -> &mut Suite {
        if self.suites.is_empty() {
            let suite = Suite::new("tests".into(), String::new(), None);
            self.suites.push(suite);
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
        suite.rows.take();
        suite.index.insert(name.to_owned(), suite.tests.len());
        suite.tests.push(TestCase {
            name: name.to_owned(),
            state: TestState::Running,
            location: None,
            reason: None,
            output: TextLog::with_limit(MAX_LINES_PER_TEST),
        });
        let position = suite.tests.len() - 1;
        self.kept += 1;
        Some((suite_index, position))
    }

    fn case(&mut self, (suite, test): (usize, usize)) -> &mut TestCase {
        &mut self.suites[suite].tests[test]
    }

    /// The test `name` of the current suite, if it is kept.
    fn known(&mut self, name: &str) -> Option<&mut TestCase> {
        let suite = self.suites.last_mut()?;
        let index = *suite.index.get(name)?;
        suite.tests.get_mut(index)
    }

    /// Takes in what the provider read from the output of this run.
    pub(crate) fn apply(&mut self, event: TestEvent) {
        match event {
            TestEvent::Suite {
                name,
                detail,
                scope,
            } => {
                // It takes several runs of a target to select many tests by name.
                let batches = self.launch.batches_exact_tests();
                if let Some(last) = self.suites.last_mut().filter(|_| batches)
                    && (&last.name, &last.detail, &last.scope) == (&name, &detail, &scope)
                {
                    last.lacks_end |= std::mem::take(&mut last.awaits_end);
                    return;
                }
                self.suites.push(Suite::new(name, detail, scope));
                self.all_ran = false;
            }
            TestEvent::Planned(count) => self.suite().plan(count),
            TestEvent::Started(name) => {
                self.test(&name);
            }
            TestEvent::Finished {
                name,
                outcome,
                location,
            } => {
                if let Some(index) = self.test(&name) {
                    self.suites[index.0].rows.take();
                    let case = self.case(index);
                    case.state = TestState::Done(outcome);
                    case.location = case.location.take().or(location);
                    if let Some(target) = &self.suites[index.0].scope {
                        self.outcomes.remember(target, name, outcome);
                    }
                }
            }
            TestEvent::Output { test, lines } => {
                if let Some(case) = self.known(&test) {
                    case.output.extend(lines);
                }
            }
            TestEvent::Failure {
                test,
                location,
                reason,
            } => {
                if let Some(case) = self.known(&test) {
                    case.location = case.location.take().or(location);
                    let cut = |reason: String| reason.chars().take(MAX_REASON).collect();
                    case.reason = case.reason.take().or(reason.map(cut));
                }
            }
            TestEvent::Summary(counts, time) => self.suite().report(counts, time),
            TestEvent::AllRan => self.all_ran = true,
        }
    }

    pub(super) fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }

    pub(crate) fn finish(&mut self, outcome: TaskOutcome, time: Duration) {
        self.ended = Some((outcome, time));
    }

    fn outcome(&self) -> Option<&TaskOutcome> {
        self.ended.as_ref().map(|(outcome, _)| outcome)
    }

    /// How many tests ended in which way, and how many have no result.
    fn totals(&self) -> (TestCounts, usize) {
        let suites = self.suites.iter().map(|suite| {
            let (counts, running) = suite.counts();
            (counts, running.max(suite.cut_off()))
        });
        suites.fold(
            (TestCounts::default(), 0),
            |(all, missing), (counts, more)| (sum(all, counts), missing + more),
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

    /// Whether any test was reported, also one without a result.
    pub(super) fn has_tests(&self) -> bool {
        self.suites.iter().any(|suite| !suite.tests.is_empty())
    }

    /// How many tests failed.
    pub(super) fn failed_count(&self) -> usize {
        self.totals().0.failed
    }

    /// How many tests the run has, if it came to the end of all of them.
    pub(super) fn count_of_all(&self) -> Option<usize> {
        let is_complete =
            matches!(self.launch.scope, Scope::Target { .. }) || self.has_run_every_suite();
        let (counts, unfinished) = self.totals();
        let count = counts.passed + counts.failed + counts.ignored + self.dropped_tests;
        let has_ended = matches!(self.outcome(), Some(TaskOutcome::Exited(_)));
        (has_ended && is_complete && unfinished == 0 && count > 0).then_some(count)
    }

    /// Whether a run that has ended left out no suite, which a successful exit or the
    /// tool tells.
    fn has_run_every_suite(&self) -> bool {
        matches!(self.outcome(), Some(TaskOutcome::Exited(code)) if *code == 0 || self.all_ran)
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

    /// What a rerun runs: the failed tests, or what is selected in Test Results.
    pub(crate) fn rerun(&self, failed: bool) -> Result<Again, String> {
        let chosen = if failed {
            Some(self.failed())
                .filter(|tests| !tests.is_empty())
                .ok_or("no test failed in the last run")?
        } else if let Some(scope) = self.whole_suite() {
            return Ok(Again::Part(scope.clone()));
        } else {
            match self.selected_tests() {
                None => return Ok(Again::Run),
                Some(tests) if tests.is_empty() => {
                    return Err("the selection lists no tests".into());
                }
                Some(tests) => tests,
            }
        };
        self.isolate(&chosen)
    }

    /// The scope of the selected suite, if a run of it has the same tests: when
    /// none were chosen by their names.
    fn whole_suite(&self) -> Option<&Scope> {
        let path = parse_node(self.selected.as_deref()?)?;
        let scope = self.suites.get(path.suite)?.scope.as_ref()?;
        let Launch {
            source,
            selected_tests,
            ..
        } = &self.launch;
        let is_whole = path.test.is_none() && source.is_none() && selected_tests.is_none();
        (is_whole && within(scope, &self.launch.scope)).then_some(scope)
    }

    /// The row that is shown as selected: the one that the user chose, or else the
    /// first failed test once the run is over.
    pub(super) fn shown(&self) -> Option<String> {
        self.selected.clone().or_else(|| {
            self.ended.as_ref()?;
            let (index, suite) =
                (self.suites.iter().enumerate()).find(|(_, suite)| suite.counts().0.failed > 0)?;
            Some(test_id(index, *suite.rows().first()?))
        })
    }

    /// The test that `node` stands for, with its suite.
    fn test_at(&self, node: &str) -> Option<(&Suite, &TestCase)> {
        let path = parse_node(node)?;
        let suite = self.suites.get(path.suite)?;
        Some((suite, suite.tests.get(path.test?)?))
    }

    /// The name of the selected test and the scope of its suite, if that has one.
    pub(super) fn chosen_test(&self) -> Result<(Option<&Scope>, &str), String> {
        let selected = self.shown();
        let test = selected.as_deref().and_then(|node| self.test_at(node));
        let (suite, case) = test.ok_or("select an individual test in Test Results")?;
        Ok((suite.scope.as_ref(), &case.name))
    }

    /// The scope that reruns only the `chosen` tests. Tests of one suite
    /// rerun in that suite's scope. Exact batches share their planned
    /// target and never repeat a name. Otherwise the names select tests in
    /// every suite of the run, so that is safe only when the run finished
    /// every suite, which a successful exit or the tool tells, and no chosen
    /// name also belongs to a test that was not chosen.
    fn isolate(&self, chosen: &[(usize, usize)]) -> Result<Again, String> {
        let mut seen = HashSet::new();
        let tests: Vec<String> = (chosen.iter())
            .map(|&(suite, test)| &self.suites[suite].tests[test].name)
            .filter(|name| seen.insert(name.as_str()))
            .cloned()
            .collect();
        if self.launch.batches_exact_tests() {
            return Ok(Again::Tests(self.launch.scope.clone(), tests));
        }
        let one_suite = chosen
            .first()
            .map(|(suite, _)| *suite)
            .filter(|first| chosen.iter().all(|(suite, _)| suite == first));
        if let Some(suite) = one_suite
            && let Some(scope) = &self.suites[suite].scope
            && within(scope, &self.launch.scope)
        {
            return Ok(Again::Tests(scope.clone(), tests));
        }
        if !self.has_run_every_suite() {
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
        Ok(Again::Tests(self.launch.scope.clone(), tests))
    }

    /// Whether the tests of a suite are shown: when it needs a look or is the only
    /// one, unless the user decided.
    fn is_open(&self, suite: usize) -> bool {
        self.opened.get(&suite).copied().unwrap_or_else(|| {
            let is_only = self.listed_suites().count() == 1;
            let state = self.suite_state(suite);
            is_only || matches!(state, RunState::Failed | RunState::Unfinished)
        })
    }

    pub(crate) fn toggle(&mut self, node: &str) {
        if let Some(path) = parse_node(node) {
            let is_open = self.is_open(path.suite);
            self.opened.insert(path.suite, !is_open);
        }
    }

    /// Whether tests that were to run have no result, although the tool may report success.
    /// Only a run that has ended can tell.
    pub(super) fn is_incomplete(&self) -> bool {
        !self.missing_names().is_empty() || self.suites.iter().any(|suite| suite.cut_off() > 0)
    }

    /// The tests that were asked for by name and have no finished result: a test of the
    /// source in its target, or those that a test configuration names.
    fn missing_names(&self) -> Vec<&str> {
        let has_result = |suite: &Suite, name: &str| {
            let test = suite.index.get(name).map(|index| &suite.tests[*index]);
            test.is_some_and(|test| matches!(test.state, TestState::Done(_)))
        };
        if let Some(SourceRunnable::Item(name) | SourceRunnable::Test(name, _)) =
            &self.launch.source
        {
            let is_target = |suite: &&Suite| suite.scope.as_ref() == Some(&self.launch.scope);
            let mut suites = self.suites.iter().filter(is_target);
            return match suites.any(|suite| has_result(suite, name)) {
                true => Vec::new(),
                false => vec![name],
            };
        }
        let chosen = self.launch.selected_tests.as_ref();
        let Some(chosen) = chosen.filter(|_| self.launch.test.is_some() && self.dropped_tests == 0)
        else {
            return Vec::new();
        };
        let names = chosen.names.iter().map(String::as_str);
        names
            .filter(|name| !self.suites.iter().any(|suite| has_result(suite, name)))
            .collect()
    }

    fn state(&self) -> RunState {
        match self.outcome() {
            None => RunState::Running,
            Some(TaskOutcome::Exited(0)) if self.is_incomplete() => RunState::Unfinished,
            Some(TaskOutcome::Exited(0)) => RunState::Passed,
            Some(TaskOutcome::Cancelled) => RunState::Unfinished,
            Some(TaskOutcome::Exited(_) | TaskOutcome::Signalled(_)) => RunState::Failed,
        }
    }

    /// How the run goes or went, in words.
    fn summary(&self) -> String {
        let (counts, unfinished) = self.totals();
        let mut parts = Vec::new();
        match self.outcome() {
            None if self.suites.is_empty() => parts.push("building\u{2026}".to_owned()),
            None => parts.push("running\u{2026}".to_owned()),
            Some(TaskOutcome::Exited(0)) => match &self.missing_names()[..] {
                [] => {}
                [_] if self.launch.source.is_some() => {
                    parts.push("the selected test has no result".to_owned());
                }
                [name] => parts.push(format!("{name} has no result")),
                [name, more @ ..] => {
                    parts.push(format!("{name} and {} more have no result", more.len()));
                }
            },
            Some(TaskOutcome::Exited(code)) if counts.failed == 0 => {
                parts.push(format!("failed with exit code {code}"));
            }
            Some(TaskOutcome::Exited(_)) => {}
            Some(TaskOutcome::Signalled(signal)) => {
                parts.push(format!("ended by signal {signal}"));
            }
            Some(TaskOutcome::Cancelled) => parts.push("stopped".to_owned()),
        }
        parts.extend(self.error.clone());
        if !self.suites.is_empty() {
            parts.push(counts_text(counts));
        } else if self.outcome() == Some(&TaskOutcome::Exited(0)) {
            parts.push("no test results recognized".to_owned());
        }
        if unfinished > 0 && self.ended.is_some() {
            parts.push(format!("{unfinished} without a result"));
        }
        if self.dropped_tests > 0 {
            parts.push(format!("{} more not listed", self.dropped_tests));
        }
        parts.join(" \u{b7} ")
    }

    /// The positions of the suites that have a row. One that lists its tests in a
    /// way that is not recognized gets one when it is over.
    fn listed_suites(&self) -> impl Iterator<Item = usize> + '_ {
        (self.suites.iter().enumerate())
            .filter(|(index, suite)| {
                suite.has_tests() || (suite.planned.is_none() && self.is_suite_over(*index))
            })
            .map(|(index, _)| index)
    }

    fn is_suite_over(&self, index: usize) -> bool {
        let is_last = index + 1 == self.suites.len();
        !is_last || self.ended.is_some() || self.suites[index].reported.is_some()
    }

    fn suite_state(&self, index: usize) -> RunState {
        let Some(suite) = self.suites.get(index) else {
            return RunState::Unfinished;
        };
        let (counts, _) = suite.counts();
        let failed = counts.failed + suite.reported.map_or(0, |reported| reported.failed);
        let is_success = self.outcome() == Some(&TaskOutcome::Exited(0));
        if failed > 0 {
            RunState::Failed
        } else if !self.is_suite_over(index) {
            RunState::Running
        } else if suite.cut_off() > 0 || !is_success && !suite.note().is_empty() {
            RunState::Unfinished
        } else if counts.passed == 0 && counts.ignored > 0 {
            RunState::Ignored
        } else {
            RunState::Passed
        }
    }

    /// A row for the run, whose project is `project`, and one for each suite. The provider
    /// of the project knows how the names of its tests are built.
    pub(crate) fn rows(
        &self,
        project: &Project,
        provider: Option<&dyn ProjectProvider>,
    ) -> Vec<TreeNode> {
        let summary = self.summary();
        let time = self.ended.as_ref().map(|(_, time)| time_text(*time));
        let detail = std::iter::once(summary.clone()).chain(time);
        let run = TreeNode {
            title: Some(format!("{}: {summary}", self.title)),
            detail: Some(detail.collect::<Vec<_>>().join(" \u{b7} ")),
            actions: vec![rerun_button()],
            ..TreeNode::leaf("run", &self.title).of_kind(RowKind::Run(self.state()))
        };
        let suites = self
            .listed_suites()
            .map(|index| self.suite_row(index, project, provider));
        std::iter::once(run).chain(suites).collect()
    }

    fn suite_row(
        &self,
        index: usize,
        project: &Project,
        provider: Option<&dyn ProjectProvider>,
    ) -> TreeNode {
        let suite = &self.suites[index];
        // Several packages can have a target with the same name.
        let package = (suite.scope.as_ref())
            .and_then(|scope| project.unit(scope.units().first()?))
            .map(|unit| unit.name.as_str())
            .filter(|package| package.replace('-', "_") != suite.name.replace('-', "_"));
        let mut parts: Vec<_> = (package.into_iter())
            .chain([suite.detail.as_str()])
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect();
        parts.push(counts_text(suite.counts().0));
        if self.is_suite_over(index) {
            parts.push(suite.note());
        }
        parts.retain(|part| !part.is_empty());
        let about = parts.join(" \u{b7} ");
        let time = suite.time.filter(|time| time.as_millis() >= 10);
        let detail = std::iter::once(about.clone()).chain(time.map(time_text));
        let is_open = self.is_open(index);
        let mut tests = Vec::new();
        if is_open || self.is_searched {
            tests.extend((suite.rows().iter()).map(|test| self.test_row(index, *test, provider)));
        }
        TreeNode {
            title: Some(format!("{}: {about}", suite.name)),
            detail: Some(detail.collect::<Vec<_>>().join(" \u{b7} ")),
            actions: vec![rerun_button()],
            is_folder: !suite.tests.is_empty(),
            ..TreeNode::folder(format!("suite:{index}"), &suite.name, is_open, tests)
                .of_kind(RowKind::Run(self.suite_state(index)))
        }
    }

    fn test_row(
        &self,
        suite: usize,
        index: usize,
        provider: Option<&dyn ProjectProvider>,
    ) -> TreeNode {
        let case = &self.suites[suite].tests[index];
        let whole = ("", case.name.as_str());
        let (above, name) = provider.map_or(whole, |it| it.split_test_name(&case.name));
        let detail = case.reason.as_deref().unwrap_or(above);
        TreeNode {
            title: Some(case.name.clone()),
            detail: Some(detail.to_owned()),
            actions: vec![rerun_button()],
            ..TreeNode::leaf(test_id(suite, index), name)
                .of_kind(RowKind::Run(case.state(self.ended.is_some())))
        }
    }

    /// What the selected test printed, or that there is nothing. `None` stands for
    /// all that the tools printed: for the run and its suites, and for a failed
    /// test whose output is only there.
    fn text(&self) -> Option<TextModel> {
        let shown = self.shown()?;
        let (_, case) = self.test_at(&shown)?;
        let state = case.state(self.ended.is_some());
        let has_failed = state == RunState::Failed;
        if case.output.is_empty() && !matches!(state, RunState::Passed | RunState::Ignored) {
            return None;
        }
        let mut header = format!("{} {}", case.name, state.label());
        if case.output.dropped() > 0 {
            header.push_str(&format!(", the last {MAX_LINES_PER_TEST} lines"));
        }
        let tone = if has_failed { Tone::Error } else { Tone::Muted };
        Some(TextModel {
            lines: case.output.clone(),
            empty_hint: "No output was reported for this test".into(),
            header: Some(TextLine::new(header, tone)),
            ..TextModel::default()
        })
    }
}

/// Runs what a row stands for once more.
fn rerun_button() -> RowAction {
    RowAction {
        command: CommandId::literal(COMMAND_RERUN_TESTS),
        args: None,
        icon: "play",
        title: "Rerun",
    }
}

fn test_id(suite: usize, test: usize) -> String {
    format!("test:{suite}:{test}")
}

/// A suite node or a test node.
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
    let (suite, test) = node.strip_prefix("test:")?.split_once(':')?;
    Some(NodePath {
        suite: suite.parse().ok()?,
        test: Some(test.parse().ok()?),
    })
}

impl ProjectWorkspace {
    /// How the test `name` of a target ended when it ran last since the project at
    /// `root` was opened.
    pub fn test_outcome(&self, root: &Path, target: &Scope, name: &str) -> Option<TestOutcome> {
        let state = self.state.borrow();
        let run = state.session_for_root(root)?.tests.as_ref()?;
        run.outcomes.get(target, name)
    }

    /// Changes when [`Self::test_outcome`] may tell something else.
    pub fn test_outcomes_revision(&self) -> u64 {
        let state = self.state.borrow();
        let sessions = std::iter::once(&state.active).chain(state.others.values());
        let runs = sessions.filter_map(|session| session.tests.as_ref());
        runs.map(|run| run.outcomes.revision).sum()
    }

    /// Opens the place where the test that `node` stands for failed, or else the
    /// test itself.
    fn open_test(&self, node: &str, cx: &mut CommandContext<'_>) {
        let state = self.state.borrow();
        let (Some(run), Some(current)) = (&state.active.tests, &state.active.current) else {
            return;
        };
        let Some((suite, case)) = run.test_at(node) else {
            return;
        };
        let known = case.location.clone();
        if let Some(place) = &known
            && place.file.starts_with(&current.project.root)
        {
            return views::open_place(cx.shell, &place.file, place.point());
        }
        let find = (suite.scope.as_ref())
            .and_then(|scope| find_test(&current.project, scope, &case.name, cx.shell));
        let missing = format!("{} was not found in the sources", case.name);
        drop(state);
        let open = move |place: Option<Location>, shell: &mut Shell| match place.or(known) {
            Some(place) => views::open_place(shell, &place.file, place.point()),
            None => shell.set_status(missing),
        };
        match find {
            Some(find) => (cx.services.host())
                .ask(find, |found, cx| open(found.ok().flatten(), cx.shell))
                .detach(),
            None => open(None, cx.shell),
        }
    }
}

/// Asks where the target `scope` declares the test `name`, if the target has a source.
pub(crate) fn find_test(
    project: &Project,
    scope: &Scope,
    name: &str,
    shell: &Shell,
) -> Option<FindTest> {
    let Scope::Target { unit, target } = scope else {
        return None;
    };
    let mut targets = project.unit(unit)?.targets.iter();
    let main = targets.find(|found| found.id == *target)?.source.clone()?;
    let unsaved = shell.documents().iter().filter_map(|document| {
        let session = document.provider.session()?;
        let file = (document.backing_file()).filter(|file| file.extension() == main.extension())?;
        (session.status().dirty).then(|| (file.to_owned(), session.text().to_string()))
    });
    Some(FindTest {
        unsaved: unsaved.collect(),
        name: name.to_owned(),
        main,
    })
}

/// Lists the active project's last test run beside what it printed.
pub(super) struct TestResultsView(pub(super) Rc<ProjectWorkspace>);

impl ViewProvider for TestResultsView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let session = &state.active;
        let (Some(run), Some(current)) = (&session.tests, &session.current) else {
            return ViewContent::Tree(TreeModel {
                empty_hint: "Test a project to see the result of each test here.".into(),
                ..TreeModel::default()
            });
        };
        let tree = TreeModel {
            roots: run.rows(&current.project, current.provider.as_deref()),
            selected: run.shown(),
            follows: Some(Followed::Nothing),
            ..TreeModel::default()
        };
        let text = run.text().unwrap_or_else(|| views::task_output(session));
        let folder = Some(current.project.root.clone());
        ViewContent::TreeText(tree, TextModel { folder, ..text })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::OpenPlace(path, point) = &event {
            views::open_place(cx.shell, path, *point);
            return Ok(());
        }
        let mut state = self.0.state.borrow_mut();
        let Some(run) = state.active.tests.as_mut() else {
            return Ok(());
        };
        match event {
            ViewEvent::TreeSelect(node) => run.selected = Some(node),
            ViewEvent::TreeToggle(node) => {
                run.toggle(&node);
                run.selected = Some(node);
            }
            ViewEvent::TreeSearch(typed) => run.is_searched = !typed.is_empty(),
            ViewEvent::TreeActivate(node) => {
                run.selected = Some(node.clone());
                drop(state);
                self.0.open_test(&node, cx);
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> TestRun {
        TestRun::new(
            1,
            "Test app".into(),
            Launch::of(Scope::Project),
            Settings::default(),
        )
    }

    fn finish(run: &mut TestRun, outcome: TaskOutcome) {
        run.finish(outcome, Duration::from_millis(2_500));
    }

    fn finished(name: &str, outcome: TestOutcome) -> TestEvent {
        TestEvent::Finished {
            name: name.into(),
            outcome,
            location: None,
        }
    }

    fn suite(name: &str) -> TestEvent {
        suite_of(name, None)
    }

    fn suite_of(name: &str, scope: Option<Scope>) -> TestEvent {
        TestEvent::Suite {
            name: name.into(),
            detail: String::new(),
            scope,
        }
    }

    fn place(line: usize) -> Location {
        Location {
            file: PathBuf::from("/work/src/lib.rs"),
            line,
            column: 5,
        }
    }

    fn event(run: &mut TestRun, event: TestEvent) {
        run.apply(event);
    }

    fn output(test: &str, lines: &[&str]) -> TestEvent {
        let lines = lines.iter().map(|line| TextLine::new(*line, Tone::Normal));
        TestEvent::Output {
            test: test.into(),
            lines: lines.collect(),
        }
    }

    /// The rows of the run, each with its state and what it says.
    fn rows(run: &TestRun) -> Vec<String> {
        fn add(node: &TreeNode, depth: usize, rows: &mut Vec<String>) {
            let Some(RowKind::Run(state)) = node.kind else {
                panic!("a row without a state: {node:?}");
            };
            let detail = node.detail.as_deref().unwrap_or_default();
            let space = "  ".repeat(depth);
            rows.push(format!("{space}{} {}: {detail}", state.label(), node.label));
            for child in &node.children {
                add(child, depth + 1, rows);
            }
        }
        let project = Project {
            workspace: None,
            provider: "tool".into(),
            name: "app".into(),
            root: PathBuf::from("/work"),
            units: Vec::new(),
        };
        let mut rows = Vec::new();
        for row in run.rows(&project, None) {
            add(&row, 0, &mut rows);
        }
        rows
    }

    fn texts(log: &TextLog) -> Vec<&str> {
        log.iter().map(|line| line.text.as_str()).collect()
    }

    #[test]
    fn results_output_and_places_are_kept_per_suite() {
        let mut run = run();
        event(&mut run, suite("unit"));
        event(&mut run, TestEvent::Planned(3));
        event(&mut run, finished("a", TestOutcome::Passed));
        event(&mut run, finished("b", TestOutcome::Failed));
        event(&mut run, finished("c", TestOutcome::Ignored));
        event(&mut run, output("b", &["it breaks", "here"]));
        for (location, reason) in [
            (Some(place(7)), None),
            (None, Some("it broke".to_owned())),
            (Some(place(9)), Some("later".to_owned())),
        ] {
            let test = "b".into();
            event(
                &mut run,
                TestEvent::Failure {
                    test,
                    location,
                    reason,
                },
            );
        }
        event(&mut run, output("b", &["note: more"]));
        event(&mut run, output("nobody", &["lost"]));
        event(
            &mut run,
            TestEvent::Summary(
                TestCounts {
                    passed: 1,
                    failed: 1,
                    ignored: 1,
                },
                None,
            ),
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
        finish(&mut run, TaskOutcome::Exited(101));
        assert_eq!(run.failed(), [(0, 1)]);
        let location = |node: &str| run.test_at(node).map(|(_, case)| case.location.clone());
        assert_eq!(location("test:0:1"), Some(Some(place(7))));
        assert_eq!(location("test:1:0"), Some(Some(place(3))));
        assert_eq!(location("test:0:0"), Some(None));
        assert_eq!(location("suite:0"), None);
        assert_eq!(location("run"), None);
        // The failed test comes first in its suite, and a suite without one is
        // closed.
        assert_eq!(
            rows(&run),
            [
                "failed Test app: 1 failed, 2 passed, 1 ignored · 2.5 s",
                "failed unit: 1 failed, 1 passed, 1 ignored",
                "  failed b: it broke",
                "  passed a: ",
                "  ignored c: ",
                "passed doc: 1 passed",
            ]
        );

        // What it printed is shown until the user chooses another row.
        assert_eq!(run.shown().as_deref(), Some("test:0:1"));
        let shown = run.text().unwrap();
        assert_eq!(shown.header.unwrap().text, "b failed");
        assert_eq!(texts(&shown.lines), ["it breaks", "here", "note: more"]);
        run.selected = Some("test:0:0".into());
        let shown = run.text().unwrap();
        assert_eq!(shown.header.unwrap().text, "a passed");
        assert!(shown.lines.is_empty());
        run.selected = Some("suite:0".into());
        assert_eq!(run.text(), None);
    }

    #[test]
    fn the_provider_is_asked_to_debug_one_test_with_the_scope_of_its_suite() {
        let mut run = run();
        let scope = Scope::Target {
            unit: "pkg".into(),
            target: "lib:pkg".into(),
        };
        event(&mut run, suite_of("unit", Some(scope.clone())));
        event(&mut run, finished("tests::sample", TestOutcome::Ignored));
        event(&mut run, suite("doc tests"));
        event(
            &mut run,
            finished("src/lib.rs - sample (line 1)", TestOutcome::Passed),
        );

        run.selected = Some("suite:0".into());
        assert!(run.chosen_test().is_err());
        run.selected = Some("test:0:0".into());
        assert_eq!(run.chosen_test(), Ok((Some(&scope), "tests::sample")));
        run.selected = Some("test:1:0".into());
        let documentation = "src/lib.rs - sample (line 1)";
        assert_eq!(run.chosen_test(), Ok((None, documentation)));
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
        assert_eq!(run.rerun(false), Ok(Again::Run));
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
            event(&mut run, suite_of(name, Some(target(name))));
            event(&mut run, finished("smoke", TestOutcome::Failed));
        }
        event(&mut run, suite("doc"));
        event(&mut run, finished("smoke", TestOutcome::Passed));
        event(&mut run, finished("doc only", TestOutcome::Passed));
        // Only a run that finished every suite lets names stand for tests.
        finish(&mut run, TaskOutcome::Exited(0));
        let selection = |run: &TestRun| run.rerun(false);

        // One suite with its own scope reruns there.
        run.selected = Some("test:1:0".into());
        assert_eq!(
            selection(&run),
            Ok(Again::Tests(target("second"), vec!["smoke".into()]))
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
            Ok(Again::Tests(Scope::Project, vec!["doc only".into()]))
        );
        // Failures of several suites share a name with a passed test.
        assert!(
            run.rerun(true)
                .unwrap_err()
                .contains("smoke in doc would run too")
        );

        // A suite scope outside the run's scope never widens it.
        let core = Launch::of(Scope::Unit("core".into()));
        let mut narrow = TestRun::new(2, "Test core".into(), core, Settings::default());
        event(&mut narrow, suite_of("elsewhere", Some(target("first"))));
        event(&mut narrow, finished("alone", TestOutcome::Failed));
        finish(&mut narrow, TaskOutcome::Exited(0));
        assert_eq!(
            narrow.rerun(true),
            Ok(Again::Tests(
                Scope::Unit("core".into()),
                vec!["alone".into()]
            ))
        );
        assert!(within(&target("x"), &Scope::Unit("app".into())));
        assert!(!within(&Scope::Project, &Scope::Unit("app".into())));
        let both = Scope::Units(vec!["app".into(), "core".into()]);
        assert!(within(&target("x"), &both));
        assert!(within(&Scope::Unit("core".into()), &both));
        assert!(!within(&both, &Scope::Unit("app".into())));
        assert!(!within(&Scope::Project, &both));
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
            finish(&mut run, outcome);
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
            Ok(Again::Tests(Scope::Project, vec!["smoke".into()]))
        );
        // A suite with its own target still reruns there after a failure.
        let mut run = run();
        event(&mut run, suite_of("first", Some(scoped.clone())));
        event(&mut run, finished("smoke", TestOutcome::Failed));
        finish(&mut run, TaskOutcome::Exited(101));
        assert_eq!(
            run.rerun(true),
            Ok(Again::Tests(scoped, vec!["smoke".into()]))
        );
    }

    #[test]
    fn failures_of_several_suites_rerun_together_when_every_suite_ran() {
        let failed = |all_ran: bool| {
            let mut run = run();
            for (name, test) in [("first", "smoke"), ("second", "late")] {
                event(&mut run, suite(name));
                event(&mut run, finished(test, TestOutcome::Failed));
                // The output of a test can look like this line.
                event(&mut run, TestEvent::AllRan);
            }
            if !all_ran {
                event(&mut run, suite("third"));
            }
            finish(&mut run, TaskOutcome::Exited(101));
            run.rerun(true)
        };
        let both = vec!["smoke".into(), "late".into()];
        assert_eq!(failed(true), Ok(Again::Tests(Scope::Project, both)));
        assert!(failed(false).is_err());
    }

    #[test]
    fn a_source_test_needs_a_result_from_its_own_target() {
        let target = Scope::Target {
            unit: "app".into(),
            target: "lib:app".into(),
        };
        let mut launch = Launch::of(target.clone());
        launch.source = Some(SourceRunnable::Item("same_case".into()));
        let mut run = TestRun::new(1, "Test app".into(), launch, Settings::default());
        let other = Scope::Target {
            unit: "app".into(),
            target: "test:other".into(),
        };
        run.apply(suite_of("other target", Some(other)));
        run.apply(finished("same_case", TestOutcome::Passed));
        finish(&mut run, TaskOutcome::Exited(0));
        assert_eq!(
            rows(&run)[0],
            "no result Test app: the selected test has no result · 1 passed · 2.5 s"
        );
        run.apply(suite_of("unit", Some(target)));
        run.apply(finished("same_case", TestOutcome::Passed));
        assert!(!run.is_incomplete());
        assert_eq!(rows(&run)[0], "passed Test app: 2 passed · 2.5 s");
    }

    #[test]
    fn a_test_that_a_configuration_names_needs_a_result() {
        let names = ["a", "gone", "lost"].map(str::to_owned).to_vec();
        let launch = Launch {
            test: Some(crate::TestConfiguration::default()),
            selected_tests: Some(
                serde_json::from_value(serde_json::json!({ "names": names, "batched": false }))
                    .unwrap(),
            ),
            ..Launch::of(Scope::Project)
        };
        let mut run = TestRun::new(1, "Test app".into(), launch, Settings::default());
        run.apply(suite("app"));
        run.apply(finished("a", TestOutcome::Passed));
        finish(&mut run, TaskOutcome::Exited(0));
        assert_eq!(
            rows(&run)[0],
            "no result Test app: gone and 1 more have no result · 1 passed · 2.5 s"
        );
        run.apply(finished("gone", TestOutcome::Passed));
        assert_eq!(
            rows(&run)[0],
            "no result Test app: lost has no result · 2 passed · 2.5 s"
        );
        run.apply(finished("lost", TestOutcome::Ignored));
        assert!(!run.is_incomplete());
    }

    #[test]
    fn several_runs_of_a_target_for_chosen_tests_are_one_suite() {
        let source = Some(SourceRunnable::TestModule("tests".into()));
        let launch = Launch {
            source,
            ..Launch::of(Scope::Project)
        };
        let mut run = TestRun::new(1, "Test app".into(), launch, Settings::default());
        for (name, outcome) in [("a", TestOutcome::Passed), ("b", TestOutcome::Failed)] {
            event(&mut run, suite("app"));
            event(&mut run, TestEvent::Planned(1));
            event(&mut run, finished(name, outcome));
            let (passed, failed) = match outcome {
                TestOutcome::Failed => (0, 1),
                _ => (1, 0),
            };
            let counts = TestCounts {
                passed,
                failed,
                ignored: 0,
            };
            event(
                &mut run,
                TestEvent::Summary(counts, Some(Duration::from_secs(1))),
            );
        }
        assert_eq!(run.suites.len(), 1);
        let suite = &run.suites[0];
        assert_eq!(suite.note(), "");
        assert_eq!(
            (suite.planned, suite.time),
            (Some(2), Some(Duration::from_secs(2)))
        );
        assert_eq!(suite.rows(), [1, 0]);
    }

    #[test]
    fn a_run_that_ends_before_its_last_test_is_not_passed() {
        let all = |passed| TestCounts {
            passed,
            ..TestCounts::default()
        };
        let source = Some(SourceRunnable::TestModule("tests".into()));
        let launch = Launch {
            source,
            ..Launch::of(Scope::Project)
        };
        // The tests of one suite run in two parts. A test ends the program with success.
        let run = |ends: [bool; 2]| {
            let mut run = TestRun::new(1, "Test app".into(), launch.clone(), Settings::default());
            for (names, has_end) in [["a", "b"], ["c", "d"]].into_iter().zip(ends) {
                event(&mut run, suite("app"));
                event(&mut run, TestEvent::Planned(2));
                event(&mut run, finished(names[0], TestOutcome::Passed));
                if has_end {
                    event(&mut run, finished(names[1], TestOutcome::Passed));
                    event(&mut run, TestEvent::Summary(all(2), None));
                }
            }
            finish(&mut run, TaskOutcome::Exited(0));
            run
        };
        for ends in [[true, false], [false, true]] {
            let run = run(ends);
            assert!(run.is_incomplete());
            assert_eq!(
                rows(&run)[..2],
                [
                    "no result Test app: 3 passed · 1 without a result · 2.5 s",
                    "no result app: 3 passed · 4 announced, 3 finished"
                ]
            );
        }
        let mut run = run([true, true]);
        assert!(!run.is_incomplete());

        // A test that writes such a line itself does not hide the end.
        event(&mut run, suite("app"));
        event(&mut run, TestEvent::Planned(1));
        event(&mut run, TestEvent::Planned(7));
        event(&mut run, finished("e", TestOutcome::Passed));
        event(&mut run, TestEvent::Summary(all(1), None));
        assert!(!run.is_incomplete());
        assert_eq!(rows(&run)[0], "passed Test app: 5 passed · 2.5 s");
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
            TestEvent::Summary(
                TestCounts {
                    passed: 2,
                    ..TestCounts::default()
                },
                None,
            ),
        );
        event(&mut run, suite("cut short"));
        event(&mut run, TestEvent::Planned(3));
        event(&mut run, finished("x", TestOutcome::Passed));
        event(&mut run, TestEvent::Started("y".into()));
        event(&mut run, suite("empty"));
        event(&mut run, TestEvent::Planned(0));
        // A suite is open when it needs a look, and one without tests is not
        // listed.
        assert_eq!(
            rows(&run),
            [
                "running Test app: running… · 2 passed",
                "no result custom harness: no tests · output not recognized as test results",
                "no result miscounted: 1 passed · the suite reported 2 passed; 1 recognized",
                "  passed a: ",
                "no result cut short: 1 passed · 3 announced, 1 finished",
                "  running y: ",
                "  passed x: ",
            ]
        );
        finish(&mut run, TaskOutcome::Cancelled);
        let stopped = rows(&run);
        assert_eq!(
            stopped[0],
            "no result Test app: stopped · 2 passed · 2 without a result · 2.5 s"
        );
        assert_eq!(stopped[5], "  no result y: ");
        assert_eq!(run.shown(), None, "no test failed");

        let mut empty = TestRun::new(
            2,
            "Test x".into(),
            Launch::of(Scope::Project),
            Settings::default(),
        );
        assert_eq!(rows(&empty), ["running Test x: building…"]);
        finish(&mut empty, TaskOutcome::Signalled(9));
        assert_eq!(rows(&empty), ["failed Test x: ended by signal 9 · 2.5 s"]);
        finish(&mut empty, TaskOutcome::Exited(101));
        assert_eq!(
            rows(&empty),
            ["failed Test x: failed with exit code 101 · 2.5 s"]
        );
        finish(&mut empty, TaskOutcome::Exited(0));
        assert_eq!(
            rows(&empty),
            ["passed Test x: no test results recognized · 2.5 s"]
        );
    }

    #[test]
    fn tests_and_output_lines_are_bounded() {
        let target = Scope::Target {
            unit: "app".into(),
            target: "lib:app".into(),
        };
        let mut run = run();
        event(&mut run, suite_of("unit", Some(target.clone())));
        event(&mut run, finished("loud", TestOutcome::Passed));
        for line in 0..MAX_LINES_PER_TEST + 3 {
            event(&mut run, output("loud", &[&line.to_string()]));
        }
        event(&mut run, TestEvent::Summary(TestCounts::default(), None));
        run.selected = Some("test:0:0".into());
        let loud = run.text().unwrap();
        assert_eq!(
            loud.header.unwrap().text,
            "loud passed, the last 1000 lines"
        );
        assert_eq!(
            (loud.lines.len(), loud.lines[0].text.as_str()),
            (1_000, "3")
        );
        for test in 1..MAX_TESTS + 2 {
            event(&mut run, finished(&test.to_string(), TestOutcome::Passed));
        }
        assert!(
            run.summary()
                .ends_with("20000 passed \u{b7} 2 more not listed")
        );
        // A repeated name finds its row, also once no more rows are kept.
        assert_eq!(run.test("1"), Some((0, 1)));
        assert_eq!(run.test("loud"), Some((0, 0)));
        assert_eq!(run.kept, MAX_TESTS);
        assert_eq!(run.dropped_tests, 2);
        // A suite with a target of its own runs there without naming its tests.
        run.selected = Some("suite:0".into());
        assert_eq!(run.rerun(false), Ok(Again::Part(target)));
    }

    #[test]
    fn the_user_opens_and_closes_suites_and_finds_tests_in_closed_ones() {
        let mut run = run();
        event(&mut run, suite("good"));
        event(&mut run, finished("shapes::ok", TestOutcome::Passed));
        assert_eq!(rows(&run).len(), 3, "the only suite is open");
        event(&mut run, suite("bad"));
        event(
            &mut run,
            finished("src/lib.rs - area (line 3)", TestOutcome::Failed),
        );
        let good = "passed good: 1 passed";
        let bad = "failed bad: 1 failed";
        let failed = "  failed src/lib.rs - area (line 3): ";
        assert_eq!(rows(&run)[1..], [good, bad, failed]);

        run.toggle("suite:0");
        run.toggle("suite:1");
        assert_eq!(rows(&run)[1..], [good, "  passed shapes::ok: ", bad]);
        run.is_searched = true;
        assert_eq!(rows(&run).len(), 5);
    }
}
