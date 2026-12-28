//! Exact test batches share one task and may begin with a target listing.

use std::collections::VecDeque;

use retrowork_platform::{Inbox, here};
use task::{OutputLine, ProcessSpec, Stream};

use super::*;

/// Delivers a tool's output under the generation of its logical task.
#[derive(Clone)]
pub(super) struct Runner {
    pub(super) generation: u64,
    pub(super) testing: bool,
    pub(super) verifying: bool,
    pub(super) project: Arc<Project>,
    pub(super) provider: Arc<dyn ProjectProvider>,
    pub(super) inbox: Inbox,
}

impl Runner {
    pub(super) fn spawn(
        &self,
        spec: &ProcessSpec,
        listing: Option<Listing>,
    ) -> Result<TaskHandle, String> {
        self.spawn_with_artifact(spec, listing, None, None, None)
    }

    pub(super) fn spawn_with_artifact(
        &self,
        spec: &ProcessSpec,
        mut listing: Option<Listing>,
        debug: Option<(ActionId, Scope)>,
        documentation: Option<Scope>,
        mut coverage: Option<CoverageRead>,
    ) -> Result<TaskHandle, String> {
        let test_records =
            self.testing && listing.is_none() && self.provider.reports_test_executables();
        let limit = if self.verifying || test_records || debug.is_some() || documentation.is_some()
        {
            task::MAX_STDOUT_RECORD_BYTES
        } else {
            task::MAX_LINE_BYTES
        };
        let mut artifact = Ok(None);
        let mut dependencies = DependencyFiles::default();
        let mut index = None;
        let started = std::time::SystemTime::now();
        let runner = self.clone();
        task::spawn_with_stdout_limit(&here(), spec, limit, move |event| {
            let update = match event {
                TaskEvent::Output(batch) => {
                    let is_listing = listing.is_some();
                    let lines = batch
                        .lines
                        .iter()
                        .filter(|line| listing.as_mut().is_none_or(|list| list.keep_line(line)))
                        .map(|line| {
                            if runner.verifying {
                                runner.provider.collect_dependency_files(&runner.project, line, &mut dependencies);
                            }
                            if index.is_none() && let Some(scope) = &documentation {
                                index = runner.provider.documentation_index(&runner.project, scope, line);
                            }
                            if let Some((action, scope)) = &debug
                                && let Some(path) = runner.provider.debug_artifact(action, &runner.project, scope, line)
                                && let Ok(previous) = &artifact
                            {
                                artifact = if previous.as_ref().is_none_or(|old| old == &path) {
                                    Ok(Some(path))
                                } else {
                                    Err("Cargo reported multiple executables for the selected target".into())
                                };
                            }
                            let mut items = runner.provider.interpret(&runner.project, line);
                            if is_listing {
                                items.retain(|item| !matches!(item, Interpretation::Test(_)));
                            }
                            items
                        })
                        .collect();
                    Update::Output { lines, batch }
                }
                TaskEvent::Finished { outcome, duration } => Update::Finished {
                    listed: listing.take().map(Listing::names),
                    artifact: std::mem::replace(&mut artifact, Ok(None)),
                    index: index.take(),
                    coverage: coverage
                        .take()
                        .filter(|_| outcome.succeeded())
                        .map(|read| Ok(coverage::Measured::read(read()?, started))),
                    inputs: if outcome.succeeded() {
                        std::mem::take(&mut dependencies).read(&runner.project.root)
                    } else {
                        CompilerInputs::default()
                    },
                    outcome,
                    duration,
                },
            };
            let generation = runner.generation;
            let _ = runner.inbox.post_blocking(Box::new(move |cx| {
                if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                    workspace.apply(generation, update, cx);
                }
            }));
        })
    }
}

/// Collects only test paths directly descended from the selected module.
/// Listing text from Cargo and unrelated test names do not enter the selection.
pub(super) struct Listing {
    prefix: String,
    test_name: fn(&OutputLine) -> Option<&str>,
    names: BTreeSet<String>,
    bytes: usize,
    overflow: bool,
}

impl Listing {
    pub(super) fn new(module: &str, test_name: fn(&OutputLine) -> Option<&str>) -> Self {
        let path = module
            .split("::")
            .map(|part| part.strip_prefix("r#").unwrap_or(part))
            .collect::<Vec<_>>()
            .join("::");
        Self {
            prefix: format!("{path}::"),
            test_name,
            names: BTreeSet::new(),
            bytes: 0,
            overflow: false,
        }
    }

    /// Returns whether to forward the line to the provider as ordinary output.
    fn keep_line(&mut self, line: &OutputLine) -> bool {
        if line.stream == Stream::Stdout && line.truncated && !line.text.starts_with('{') {
            self.overflow = true;
            return false;
        }
        let Some(name) = (self.test_name)(line) else {
            return true;
        };
        if !self.overflow && name.starts_with(&self.prefix) && !self.names.contains(name) {
            self.bytes += name.len();
            if self.names.len() >= testing::MAX_TESTS || self.bytes > 2 * 1024 * 1024 {
                self.overflow = true;
            } else {
                self.names.insert(name.to_owned());
            }
        }
        false
    }

    fn names(self) -> Result<Vec<String>, String> {
        if self.overflow {
            return Err("the module's test listing exceeded the supported size".into());
        }
        if self.names.is_empty() {
            return Err("the selected target lists no tests in this module".into());
        }
        Ok(self.names.into_iter().collect())
    }
}

/// Carries the original process settings and outcome across listing and batches.
pub(super) struct BatchRun {
    runner: Runner,
    spec: ProcessSpec,
    remaining: VecDeque<Vec<String>>,
    outcome: TaskOutcome,
    duration: Duration,
    pub(super) stopped: bool,
}

impl BatchRun {
    pub(super) fn new(runner: Runner, spec: ProcessSpec) -> Self {
        Self {
            runner,
            spec,
            remaining: VecDeque::new(),
            outcome: TaskOutcome::Exited(0),
            duration: Duration::ZERO,
            stopped: false,
        }
    }

    pub(super) fn queue(&mut self, tests: &[String]) -> Result<(), String> {
        self.remaining = self
            .runner
            .provider
            .plan_exact_test_batches(&self.spec, tests)?;
        Ok(())
    }

    pub(super) fn next(&mut self) -> Option<ProcessSpec> {
        let args = self.remaining.pop_front()?;
        let mut spec = self.spec.clone();
        spec.args = args;
        Some(spec)
    }

    /// Records a stage outcome and starts the next stage, if any, which is
    /// returned with its command and how a person would type it. Stop takes
    /// effect even when the preceding process exited before its event arrived.
    pub(super) fn advance(
        &mut self,
        outcome: TaskOutcome,
        duration: Duration,
        listed: Option<Result<Vec<String>, String>>,
    ) -> Result<Option<(TaskHandle, String, String)>, String> {
        self.duration += duration;
        if self.stopped || outcome == TaskOutcome::Cancelled {
            self.outcome = TaskOutcome::Cancelled;
            return Ok(None);
        }
        if !outcome.succeeded() {
            self.outcome = outcome.clone();
        }
        if let Some(listed) = listed {
            if !outcome.succeeded() {
                return Ok(None);
            }
            self.queue(&listed?)?;
        } else if matches!(outcome, TaskOutcome::Signalled(_)) {
            return Ok(None);
        }
        let Some(spec) = self.next() else {
            return Ok(None);
        };
        let typed = self.runner.provider.typed(&spec).command_line();
        self.runner
            .spawn(&spec, None)
            .map(|handle| Some((handle, spec.command_line(), typed)))
    }

    pub(super) fn result(self) -> (TaskOutcome, Duration) {
        (self.outcome, self.duration)
    }
}
