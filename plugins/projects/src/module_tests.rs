//! Exact test batches share one task and may begin with a target listing.

use std::collections::VecDeque;

use task::{OutputLine, Stream};

use super::{actions::RunTool, *};

/// Collects only test paths directly descended from the selected module.
/// Listing text from Cargo and unrelated test names do not enter the selection.
pub(super) struct Listing {
    prefix: String,
    names: BTreeSet<String>,
    bytes: usize,
    overflow: bool,
}

impl Listing {
    pub(super) fn new(module: &str) -> Self {
        let path = module
            .split("::")
            .map(|part| part.strip_prefix("r#").unwrap_or(part))
            .collect::<Vec<_>>()
            .join("::");
        Self {
            prefix: format!("{path}::"),
            names: BTreeSet::new(),
            bytes: 0,
            overflow: false,
        }
    }

    /// Returns whether to forward the line to the provider as ordinary output.
    pub(super) fn keep_line(&mut self, provider: &dyn ProjectProvider, line: &OutputLine) -> bool {
        if line.stream == Stream::Stdout && line.truncated && !line.text.starts_with('{') {
            self.overflow = true;
            return false;
        }
        let Some(name) = provider.listed_test(line) else {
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

    pub(super) fn names(self) -> Result<Vec<String>, String> {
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
    provider: Arc<dyn ProjectProvider>,
    /// Runs a batch once it has the arguments for that.
    tool: RunTool,
    remaining: VecDeque<Vec<String>>,
    outcome: TaskOutcome,
    duration: Duration,
    pub(super) stopped: bool,
}

impl BatchRun {
    pub(super) fn new(provider: Arc<dyn ProjectProvider>, tool: RunTool) -> Self {
        Self {
            provider,
            tool,
            remaining: VecDeque::new(),
            outcome: TaskOutcome::Exited(0),
            duration: Duration::ZERO,
            stopped: false,
        }
    }

    pub(super) fn provider(&self) -> &dyn ProjectProvider {
        &*self.provider
    }

    pub(super) fn queue(&mut self, tests: &[String]) -> Result<(), String> {
        self.remaining = (self.provider).plan_exact_test_batches(&self.tool.spec, tests)?;
        Ok(())
    }

    pub(super) fn next(&mut self) -> Option<RunTool> {
        let args = self.remaining.pop_front()?;
        let mut tool = self.tool.clone();
        tool.spec.args = args;
        Some(tool)
    }

    /// Records a stage outcome and returns the next stage, if any. Stop takes
    /// effect even when the preceding process exited before its event arrived.
    pub(super) fn advance(
        &mut self,
        outcome: TaskOutcome,
        duration: Duration,
        listed: Option<Result<Vec<String>, String>>,
    ) -> Result<Option<RunTool>, String> {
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
        Ok(self.next())
    }

    pub(super) fn result(self) -> (TaskOutcome, Duration) {
        (self.outcome, self.duration)
    }
}
