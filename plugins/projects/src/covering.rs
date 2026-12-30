//! Finds the tests that run some lines.

use std::{
    iter,
    ops::Range,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
};

use retrowork_host::{
    place::Place,
    task::ProcessSpec,
    work::{Link, Lost, Never, Work},
};
use serde::{Deserialize, Serialize};

use crate::{BuildConfiguration, Duration, Project, Scope, works};

/// How long news are collected before the window hears them.
const PAUSE: Duration = Duration::from_millis(100);

/// Runs each test by itself to see which lines of a package it runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FindCoveringTests {
    /// The project that has the package. Its provider does it.
    pub project: Arc<Project>,
    /// The build configuration.
    pub build: Option<BuildConfiguration>,
    /// What the provider knows about the tools.
    #[serde(with = "retrowork_host::json")]
    pub facts: serde_json::Value,
    /// What the provider planned to run the tests with coverage, with the
    /// environment of the build configuration.
    pub spec: ProcessSpec,
    /// A file of the package.
    pub file: PathBuf,
}

impl Work for FindCoveringTests {
    const NAME: &'static str = "find covering tests";
    type Request = Never;
    /// What was learned within a short time.
    type Event = Vec<CoveringNews>;
    /// Why it ended early. What was told until then holds.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Never, Vec<CoveringNews>>) -> Self::Answer {
        let provider = works::provider(place, &self.project.provider)?;
        let (sender, learned) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                while let Ok(first) = learned.recv() {
                    thread::sleep(PAUSE);
                    link.tell(iter::once(first).chain(learned.try_iter()).collect());
                }
            });
            let tell = move |news| {
                let _ = sender.send(news);
            };
            provider.covering_tests(place, &self, link.over(), &tell)
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The lines of a source that have code, in runs and counted from zero. True means
/// that a test ran them.
pub type SourceLines = (PathBuf, Vec<(Range<usize>, bool)>);

/// What [`FindCoveringTests`] tells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoveringNews {
    /// What the tool does to build the tests.
    Building(String),
    /// The tests are built.
    Built {
        /// How many there are.
        tests: usize,
        /// The sources whose lines are looked at, with the text that was built.
        sources: Vec<(PathBuf, String)>,
    },
    /// One of the tests ran.
    Ran(CoveringTest),
}

/// What one test did when it ran by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoveringTest {
    /// Its name with its modules.
    pub name: String,
    /// The target that has it.
    pub scope: Scope,
    /// Whether it passed.
    pub passed: bool,
    /// What it ran of the sources, or why that is not known.
    pub lines: Result<Vec<SourceLines>, String>,
}
