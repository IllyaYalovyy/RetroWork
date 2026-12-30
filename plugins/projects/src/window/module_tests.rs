//! Exact test batches share one task and may begin with a target listing.

use std::collections::VecDeque;

use super::*;
use crate::ProjectProvider;
use crate::run::RunTool;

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
        if self.tool.wanted.coverage && self.remaining.len() > 1 {
            return Err("there are more tests than one coverage run can take".into());
        }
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
