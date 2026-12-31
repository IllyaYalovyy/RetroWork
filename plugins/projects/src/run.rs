//! Runs the tool of an action beside the files of its project.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use retrowork_host::{
    RunEnd, RunEvent, Stop,
    place::Place,
    run,
    task::{OutputLine, ProcessSpec, TaskOutcome},
    work::{Link, Lost, Question, Work},
};
use serde::{Deserialize, Serialize};

use crate::{
    ActionId, BuildConfiguration, CargoOutput, CompilerInputs, DependencyFiles, Interpretation,
    OutputReader, Project, ProjectProvider, Scope, coverage::Measured, module_tests::Listing,
    works,
};

/// Runs a tool of a project. The window hears what its lines mean.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RunTool {
    /// How the tool is started.
    pub(crate) spec: ProcessSpec,
    /// The bytes kept of each line on standard output.
    pub(crate) stdout_limit: usize,
    /// The project whose provider reads the output.
    pub(crate) project: Arc<Project>,
    /// A folder that has to be there, and what to say if it is not.
    pub(crate) needs: Option<(PathBuf, String)>,
    /// What else is wanted from the output.
    pub(crate) wanted: Wanted,
}

/// What a tool is run for, besides what it prints.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Wanted {
    /// The names of the tests in this module. The tool lists them then, and runs none.
    pub(crate) tests_in: Option<String>,
    /// The program for a debugger that it builds for this action.
    pub(crate) program: Option<(ActionId, Scope)>,
    /// The first page of the documentation that it writes about this.
    pub(crate) documentation: Option<Scope>,
    /// Whether the lines that the tests run are to be measured.
    pub(crate) coverage: bool,
    /// The configuration of the build that is measured, if there is one.
    pub(crate) build: Option<BuildConfiguration>,
    /// Whether it has done all its work, and which sources it has read.
    pub(crate) verdict: bool,
}

/// What [`RunTool`] tells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ToolEvent {
    /// The tool runs.
    Started,
    /// It printed something.
    Printed {
        /// What each line means.
        lines: Vec<Vec<Interpretation>>,
        /// What the tool does now, if the lines tell that and a verdict is wanted.
        progress: Option<String>,
    },
}

/// How a tool ended.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ToolEnd {
    pub(crate) outcome: TaskOutcome,
    /// From its start to its exit.
    pub(crate) duration: Duration,
    pub(crate) found: Found,
}

/// What a tool had that was [wanted](Wanted).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Found {
    /// The names of the tests in the module, or why they are not known.
    pub(crate) tests: Option<Result<Vec<String>, String>>,
    /// The programs for the debugger. There should be one.
    pub(crate) programs: BTreeSet<PathBuf>,
    /// The first page of the documentation.
    pub(crate) documentation: Option<PathBuf>,
    /// The measured lines of a tool that succeeded, or why they are not known.
    pub(crate) coverage: Option<Result<Measured, String>>,
    /// What tells whether the tool has done all its work.
    pub(crate) output: CargoOutput,
    /// The sources that a tool has read that succeeded.
    pub(crate) inputs: CompilerInputs,
}

impl Work for RunTool {
    const NAME: &'static str = "run a tool of a project";
    type Request = Stop;
    type Event = ToolEvent;
    /// Fails when the tool cannot start.
    type Answer = Result<ToolEnd, String>;

    fn run(mut self, place: &Place, link: &Link<Stop, ToolEvent>) -> Self::Answer {
        let files = place.files();
        if let Some((folder, reason)) = self.needs.take()
            && !files.is_dir(&folder)
        {
            return Err(reason);
        }
        let provider = works::provider(place, &self.project.provider)?;
        let report = (self.wanted.coverage)
            .then(|| {
                let build = self.wanted.build.as_ref();
                provider.prepare_coverage(files, &self.project, build, &mut self.spec)
            })
            .transpose()?;
        let mut reader = Reader {
            output: provider.output_reader(files, &self.project),
            provider: &**provider,
            project: &self.project,
            listing: self.wanted.tests_in.as_deref().map(Listing::new),
            dependencies: DependencyFiles::default(),
            found: Found::default(),
            wanted: &self.wanted,
        };
        let started = SystemTime::now();
        let RunEnd { outcome, duration } =
            run(place, &self.spec, self.stdout_limit, link, |event| {
                link.tell(match event {
                    RunEvent::Started { .. } => ToolEvent::Started,
                    RunEvent::Output(lines) => reader.read(&lines),
                });
            })?;
        if let Some(last) = reader.finish() {
            link.tell(last);
        }
        let Reader {
            listing,
            dependencies,
            mut found,
            ..
        } = reader;
        found.tests = listing.map(Listing::names);
        if outcome.succeeded() {
            let read = |report| Ok(Measured::read(files, report, started));
            found.coverage = report.map(|report| report(files).and_then(read));
            if self.wanted.verdict {
                found.inputs = dependencies.read(files, &self.project.root);
            }
        }
        Ok(ToolEnd {
            outcome,
            duration,
            found,
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Asks for the first page of a documentation, which can be gone by now.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ShowDocumentation(pub(crate) PathBuf);

impl Question for ShowDocumentation {
    const NAME: &'static str = "show a documentation";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        (place.files().is_file(&self.0))
            .ok_or_else(|| "the generated index is missing; build documentation again".into())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Reads the output of a tool.
struct Reader<'a> {
    output: Box<dyn OutputReader + 'a>,
    provider: &'a dyn ProjectProvider,
    project: &'a Project,
    wanted: &'a Wanted,
    listing: Option<Listing>,
    dependencies: DependencyFiles,
    found: Found,
}

impl Reader<'_> {
    fn read(&mut self, lines: &[OutputLine]) -> ToolEvent {
        let mut progress = None;
        if self.wanted.verdict {
            for line in lines {
                progress = self.found.output.observe(line).or(progress);
            }
        }
        ToolEvent::Printed {
            lines: lines
                .iter()
                .filter_map(|line| self.read_line(line))
                .collect(),
            progress,
        }
    }

    /// What a line means, unless it only lists a test.
    fn read_line(&mut self, line: &OutputLine) -> Option<Vec<Interpretation>> {
        let Self {
            provider, project, ..
        } = *self;
        if let Some(listing) = &mut self.listing
            && !listing.keep_line(provider, line)
        {
            return None;
        }
        if self.wanted.verdict {
            provider.collect_dependency_files(project, line, &mut self.dependencies);
        }
        if self.found.documentation.is_none()
            && let Some(scope) = &self.wanted.documentation
        {
            self.found.documentation = provider.documentation_index(project, scope, line);
        }
        if let Some((action, scope)) = &self.wanted.program {
            let program = provider.debug_artifact(action, project, scope, line);
            self.found.programs.extend(program);
        }
        let items = self.output.read(line);
        Some(self.wanted_items(items))
    }

    /// What is still to be told when the tool has ended.
    fn finish(&mut self) -> Option<ToolEvent> {
        let items = self.output.finish();
        let items = self.wanted_items(items);
        (!items.is_empty()).then(|| ToolEvent::Printed {
            lines: vec![items],
            progress: None,
        })
    }

    /// `items` without results of tests, if they are only listed.
    fn wanted_items(&self, mut items: Vec<Interpretation>) -> Vec<Interpretation> {
        if self.listing.is_some() {
            items.retain(|item| !matches!(item, Interpretation::Test(_)));
        }
        items
    }
}
