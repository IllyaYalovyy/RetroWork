//! Runs tests as if some files had other contents.

use std::{
    mem,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_host::{
    place::Place,
    task::{self, OutputLine, ProcessSpec, Stream},
    work::Cancellation,
};
use retrowork_platform::{Severity, TextLine, trial::Trial};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    ActionId, BuildConfiguration, Diagnostic, FindCoveringTests, Interpretation, OutputReader,
    Project, ProjectProvider, Request, Scope, TestEvent, TestOutcome, works,
};

/// The most that is kept of what one test wrote, in bytes.
const MAX_OUTPUT: usize = 1 << 20;

pub(crate) const NO_TOOL: &str = "The project has no build tool";

/// What it takes to run tests of a project: its build tool and the build
/// configuration that is chosen.
#[derive(Debug, Serialize, Deserialize)]
pub struct TestSetup {
    /// The project of the tests.
    pub project: Arc<Project>,
    pub(crate) build: Option<BuildConfiguration>,
    #[serde(with = "retrowork_host::json")]
    pub(crate) facts: Value,
}

/// How certain tests of a project are run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TestPlan {
    /// Starts the tool.
    pub spec: ProcessSpec,
    /// The project of the tests.
    pub project: Arc<Project>,
}

impl TestSetup {
    /// Runs all tests that can run the code in `files`.
    pub fn plan_for_changes(self, place: &Place, files: &[PathBuf]) -> Result<TestPlan, String> {
        let provider = works::provider_of(place, &self.project)?.ok_or(NO_TOOL)?;
        let scope = scope_for_changes(&self.project, Some(&**provider), files)?;
        self.plan(&**provider, &scope, &[])
    }

    /// Runs the tests in `scope` with a name that contains one of `names`, or
    /// all of them.
    pub(crate) fn plan(
        self,
        provider: &dyn ProjectProvider,
        scope: &Scope,
        names: &[String],
    ) -> Result<TestPlan, String> {
        let mut spec = self.spec(provider, &self.request(&ActionId::TEST, scope, names))?;
        // What the tool says itself is not what a test wrote.
        spec.merge_output = false;
        Ok(TestPlan {
            spec,
            project: self.project,
        })
    }

    /// Finds out which tests in `scope` run which lines of the unit of `file`.
    pub(crate) fn covering_tests(
        self,
        provider: &dyn ProjectProvider,
        scope: &Scope,
        file: &Path,
    ) -> Result<FindCoveringTests, String> {
        Ok(FindCoveringTests {
            spec: self.spec(provider, &self.request(&ActionId::COVERAGE, scope, &[]))?,
            project: self.project,
            build: self.build,
            facts: self.facts,
            file: file.into(),
        })
    }

    fn request<'a>(
        &'a self,
        action: &'a ActionId,
        scope: &'a Scope,
        names: &'a [String],
    ) -> Request<'a> {
        Request {
            in_terminal: false,
            action,
            scope,
            arguments: names,
            build: self.build.as_ref(),
            working_directory: None,
            facts: &self.facts,
        }
    }

    /// Starts the tool for `request` with the variables of the build
    /// configuration.
    fn spec(
        &self,
        provider: &dyn ProjectProvider,
        request: &Request<'_>,
    ) -> Result<ProcessSpec, String> {
        let mut spec = provider.plan(&self.project, request)?;
        if let Some(build) = &self.build {
            // What the tool itself needs comes first.
            let needed = mem::replace(&mut spec.env, build.environment.clone());
            spec.env.extend(needed);
        }
        Ok(spec)
    }
}

/// One test that ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RanTest {
    /// Its name with its modules.
    pub name: String,
    /// How it ended.
    pub outcome: TestOutcome,
    /// What it wrote, which the tool shows of tests that failed.
    pub output: String,
}

/// How long a run may take.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Until the first test starts.
    pub build: Duration,
    /// From then on.
    pub tests: Duration,
}

/// What a run of the tests showed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrialRun {
    /// The tests that ran to their end.
    pub tests: Vec<RanTest>,
    /// Why the code does not build.
    pub errors: Vec<Diagnostic>,
    /// Whether the tool found nothing wrong.
    pub succeeded: bool,
    /// How long the tests ran, if they came to that.
    pub took: Option<Duration>,
    /// Whether that was longer than they may, so that they were stopped.
    pub hangs: bool,
    /// The last line of its messages, which can say why it stopped.
    pub last_words: String,
}

impl TestPlan {
    /// Runs the tests in `trial`. Nothing of the run is left when this returns.
    pub fn run(
        &self,
        trial: &Trial,
        limits: Limits,
        stop: &Cancellation,
    ) -> Result<TrialRun, String> {
        let place = trial.place();
        let provider = works::provider_of(place, &self.project)?.ok_or(NO_TOOL)?;
        let spec = trial.run(self.spec.clone());
        let spec = spec.map_err(|error| error.to_string())?;
        let started = Instant::now();
        let mut reader = Reader {
            output: provider.output_reader(place.files(), &self.project),
            run: TrialRun::default(),
            begun: None,
        };
        let outcome = task::follow(place, &spec, task::MAX_STDOUT_RECORD_BYTES, |line| {
            line.into_iter().for_each(|line| reader.read(line));
            reader.run.hangs = match reader.begun {
                Some(begun) => begun.elapsed() > limits.tests,
                None => started.elapsed() > limits.build,
            };
            !reader.run.hangs && !stop.is_cancelled()
        })?;
        if stop.is_cancelled() {
            return Err("The tests were stopped".into());
        }
        reader.finish();
        reader.run.succeeded = outcome.succeeded();
        let Reader { mut run, begun, .. } = reader;
        // Most containers forbid what the trial needs, which this tool says first.
        if let Some(reason) = run.last_words.strip_prefix("unshare: ") {
            return Err(format!(
                "Tests cannot run apart from your files on this system: {reason}"
            ));
        }
        if run.hangs && begun.is_none() {
            let minutes = limits.build.as_secs() / 60;
            return Err(format!("The code does not build within {minutes} minutes"));
        }
        run.took = begun.map(|begun| begun.elapsed());
        if run.last_words.is_empty() {
            run.last_words = format!("{} said nothing", self.spec.program);
        }
        Ok(run)
    }
}

/// Takes in the output of a run.
struct Reader<'a> {
    output: Box<dyn OutputReader + 'a>,
    run: TrialRun,
    /// When the first test began.
    begun: Option<Instant>,
}

impl Reader<'_> {
    fn read(&mut self, line: &OutputLine) {
        // The tool speaks on one stream and the tests on the other. Their lines
        // can get here in another order than they were written.
        let is_from_tool = line.stream == Stream::Stderr;
        let meaning = self.output.read(line);
        self.hear(meaning, is_from_tool);
        if is_from_tool && !line.text.trim().is_empty() {
            self.run.last_words.clone_from(&line.text);
        }
    }

    fn finish(&mut self) {
        let meaning = self.output.finish();
        self.hear(meaning, false);
    }

    /// Takes in what the output says.
    fn hear(&mut self, meaning: Vec<Interpretation>, is_from_tool: bool) {
        // The line with the place of a failure is about the file of the trial, which the
        // user does not have.
        let names_place = meaning.iter().any(|it| {
            matches!(it, Interpretation::Test(TestEvent::Failure { location, .. })
                if location.is_some())
        });
        for meaning in meaning {
            match meaning {
                Interpretation::Test(event) => {
                    self.begun.get_or_insert_with(Instant::now);
                    match event {
                        _ if is_from_tool => {}
                        TestEvent::Finished { name, outcome, .. } => self.run.tests.push(RanTest {
                            name,
                            outcome,
                            output: String::new(),
                        }),
                        TestEvent::Output { test, lines } if !names_place => {
                            self.keep(&test, &lines);
                        }
                        _ => {}
                    }
                }
                Interpretation::Diagnostic(problem) if problem.severity == Severity::Error => {
                    self.run.errors.push(problem);
                }
                _ => {}
            }
        }
    }

    /// Keeps what the test called `name` printed, up to a limit.
    fn keep(&mut self, name: &str, lines: &[TextLine]) {
        let mut tests = self.run.tests.iter_mut().rev();
        let Some(test) = tests.find(|test| test.name == name) else {
            return;
        };
        for line in lines {
            if test.output.len() + line.text.len() < MAX_OUTPUT {
                test.output.push_str(&line.text);
                test.output.push('\n');
            }
        }
    }
}

/// The units whose tests can run the code in `files`. These are all of them for a
/// file that the whole project is built with, such as the lock file.
pub(crate) fn scope_for_changes(
    project: &Project,
    provider: Option<&dyn ProjectProvider>,
    files: &[PathBuf],
) -> Result<Scope, String> {
    let mut shared = provider.into_iter().flat_map(|provider| {
        let manifest = provider.workspace_manifest(&project.root);
        (manifest.into_iter()).chain(provider.discovery_inputs(project))
    });
    let units: Vec<_> = if shared.any(|input| files.contains(&input)) {
        project.units.iter().map(|unit| unit.id.clone()).collect()
    } else {
        project.units_that_run(files).into_iter().collect()
    };
    match units.as_slice() {
        [] => Err("The changes are in no package of the project".into()),
        [unit] => Ok(Scope::Unit(unit.clone())),
        _ => Ok(Scope::Units(units)),
    }
}
