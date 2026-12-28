//! Runs tests that nobody has read yet, in a trial of the project.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use retrowork_host::work::Cancellation;
use retrowork_platform::trial::Trial;
use retrowork_projects::{
    TestOutcome,
    trial::{Limits, RanTest, TestPlan, TrialRun},
};

use crate::test_code::{self, Added, Place};

/// How long the tests may take.
const LIMITS: Limits = Limits {
    build: Duration::from_secs(10 * 60),
    tests: Duration::from_secs(60),
};

/// What running a test showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    Passed,
    /// It fails with this output.
    Failed(String),
    /// Why it did not run.
    Unusable(String),
}

/// Tests that go into one file, with all that is needed to try them.
pub(crate) struct Job {
    /// Runs the tests, by the names that they have in a trial.
    pub(crate) plan: TestPlan,
    /// Where the tools of the trial write.
    pub(crate) space: PathBuf,
    /// The project folder.
    pub(crate) root: PathBuf,
    /// The path of the file from there, its text, and the place for tests in it.
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    pub(crate) place: Place,
    /// Other files whose text is not on disk.
    pub(crate) unsaved: Vec<(PathBuf, String)>,
    pub(crate) imports: Vec<String>,
    pub(crate) tests: Vec<String>,
}

/// What trying the tests of a job showed.
pub(crate) struct Tried {
    /// For each test.
    pub(crate) found: Vec<Found>,
    /// The imports that exist.
    pub(crate) imports: Vec<String>,
}

impl Job {
    /// The file with `tests`.
    fn with(&self, tests: &[&str]) -> Result<Added, String> {
        test_code::add(&self.text, self.place, &self.imports, tests)
    }

    /// Tries the tests. The error says why none could run.
    pub(crate) fn run(mut self, stop: &Cancellation) -> Result<Tried, String> {
        let mut found: Vec<Option<Found>> = vec![None; self.tests.len()];
        let mut fitting = Vec::new();
        for (test, found) in self.tests.iter().zip(&mut found) {
            fitting.push(test.as_str());
            if let Err(problem) = self.with(&fitting) {
                fitting.pop();
                *found = Some(Found::Unusable(problem));
            }
        }
        let trial = Trial::new(&self.root, &self.space).map_err(|error| error.to_string())?;
        let set =
            |path: &Path, text: &str| (trial.set(path, text)).map_err(|error| error.to_string());
        for (path, text) in &self.unsaved {
            set(path, text)?;
        }
        loop {
            let left: Vec<_> = (0..found.len()).filter(|at| found[*at].is_none()).collect();
            if left.is_empty() {
                break;
            }
            let codes = left.iter().map(|at| test_code::for_trial(&self.tests[*at]));
            let codes: Vec<_> = codes.collect();
            let added = self.with(&codes.iter().map(String::as_str).collect::<Vec<_>>())?;
            set(&self.path, &added.text)?;
            let run = self.plan.run(&trial, LIMITS, stop)?;
            if run.errors.is_empty() {
                if run.tests.is_empty() && !run.succeeded && !run.hangs {
                    return Err(run.last_words);
                }
                for (at, code) in left.into_iter().zip(codes) {
                    found[at] = Some(result(&run, &code));
                }
                break;
            }
            // What does not compile is left out, so that the others can run.
            let file = self.root.join(&self.path);
            let before = (left.len(), self.imports.len());
            for error in &run.errors {
                let Some(place) = error.location.as_ref().filter(|place| place.file == file) else {
                    continue;
                };
                if let Some(test) = added.test_on(place.line) {
                    // The first error is the one that led to the others.
                    let problem = || Found::Unusable(test_code::after_trial(&error.message));
                    found[left[test]].get_or_insert_with(problem);
                } else if let Some(line) = added.text.lines().nth(place.line.saturating_sub(1)) {
                    self.imports.retain(|import| import != line.trim());
                }
            }
            let left = found.iter().filter(|found| found.is_none()).count();
            if (left, self.imports.len()) == before {
                let problem = &run.errors[0].message;
                return Err(format!("The project does not compile: {problem}"));
            }
        }
        Ok(Tried {
            found: found.into_iter().flatten().collect(),
            imports: self.imports,
        })
    }
}

/// What `run` says about the tests in `code`, which has their names in a trial.
fn result(run: &TrialRun, code: &str) -> Found {
    for name in test_code::test_names(code) {
        // It can run more than once: in several programs, or with several values.
        let has_name = |test: &&RanTest| test.name.split("::").any(|part| part == name);
        let ran: Vec<_> = run.tests.iter().filter(has_name).collect();
        if let Some(test) = (ran.iter()).find(|test| test.outcome == TestOutcome::Failed) {
            return Found::Failed(test_code::after_trial(test.output.trim()));
        }
        if ran.iter().any(|test| test.outcome == TestOutcome::Ignored) {
            return Found::Unusable("The test is ignored".into());
        }
        if ran.is_empty() {
            return Found::Unusable(if run.hangs {
                format!("It did not end within {} seconds", LIMITS.tests.as_secs())
            } else if run.succeeded {
                "It did not run".into()
            } else {
                format!("It did not run: {}", run.last_words.trim())
            });
        }
    }
    Found::Passed
}
