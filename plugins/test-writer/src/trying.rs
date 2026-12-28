//! Runs tests that nobody has read yet, in a trial of the project.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use retrowork_host::{
    place::Place,
    work::{Link, Lost, Never, Work},
};
use retrowork_platform::trial::Trial;
use retrowork_projects::{
    TestOutcome,
    trial::{Limits, RanTest, TestPlan, TrialRun},
};
use serde::{Deserialize, Serialize};

use crate::{
    home,
    test_code::{self, Added, Section},
};

/// How long the tests may take.
const LIMITS: Limits = Limits {
    build: Duration::from_secs(10 * 60),
    tests: Duration::from_secs(60),
};

/// What running a test showed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Found {
    Passed,
    /// It fails with this output.
    Failed(String),
    /// Why it did not run.
    Unusable(String),
}

/// Tries tests that go into one file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct TryTests {
    /// Runs the tests, by the names that they have in a trial.
    pub(crate) plan: TestPlan,
    /// The project folder.
    pub(crate) root: PathBuf,
    /// The path of the file from there, its text if it is open, and the place for
    /// tests in it.
    pub(crate) path: PathBuf,
    pub(crate) text: Option<String>,
    pub(crate) section: Section,
    /// Other files whose text is not on disk.
    pub(crate) unsaved: Vec<(PathBuf, String)>,
    pub(crate) imports: Vec<String>,
    pub(crate) tests: Vec<String>,
}

/// What trying the tests showed.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Tried {
    /// For each test.
    pub(crate) found: Vec<Found>,
    /// The imports that exist.
    pub(crate) imports: Vec<String>,
}

impl Work for TryTests {
    const NAME: &'static str = "try new tests";
    type Request = Never;
    type Event = Never;
    /// The error says why none could run.
    type Answer = Result<Tried, String>;

    fn run(mut self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let text = match self.text.take() {
            Some(text) => text,
            None => home::read(place.files(), &self.root.join(&self.path))?,
        };
        let section = self.section;
        let with = |imports: &[String], tests: &[&str]| -> Result<Added, String> {
            test_code::add(&text, section, imports, tests)
        };
        let mut found: Vec<Option<Found>> = vec![None; self.tests.len()];
        let mut fitting = Vec::new();
        for (test, found) in self.tests.iter().zip(&mut found) {
            fitting.push(test.as_str());
            if let Err(problem) = with(&self.imports, &fitting) {
                fitting.pop();
                *found = Some(Found::Unusable(problem));
            }
        }
        let trial = Trial::new(place, &self.root).map_err(|error| error.to_string())?;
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
            let tests: Vec<_> = codes.iter().map(String::as_str).collect();
            let added = with(&self.imports, &tests)?;
            set(&self.path, &added.text)?;
            let run = self.plan.run(&trial, LIMITS, link.over())?;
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

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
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
