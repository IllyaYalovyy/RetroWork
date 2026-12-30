//! What the output of Cargo says about a check or a build.

use retrowork_host::task::{self, OutputLine, TaskOutcome};
use serde::{Deserialize, Serialize};

/// The evidence needed to interpret Cargo's exit status.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CargoOutput {
    pub(crate) complete: Option<bool>,
    pub(crate) error: Option<String>,
}

impl CargoOutput {
    /// Records Cargo's final JSON marker and returns any reported progress.
    pub fn observe(&mut self, line: &OutputLine) -> Option<String> {
        let text = line.text.trim();
        if line.stream == task::Stream::Stdout {
            if !line.truncated
                && text.starts_with('{')
                && text.contains("\"build-finished\"")
                && let Ok(record) = serde_json::from_str::<serde_json::Value>(text)
                && record["reason"] == "build-finished"
            {
                self.complete = record["success"].as_bool();
            }
        } else {
            if text.starts_with("error:") {
                self.error = Some(short(text));
            }
            return [
                "Checking ",
                "Compiling ",
                "Building [",
                "Downloading ",
                "Updating ",
            ]
            .iter()
            .any(|prefix| text.starts_with(prefix))
            .then(|| short(text));
        }
        None
    }

    /// Combines the process outcome, compiler diagnostics and Cargo's final record.
    pub fn verdict(&self, outcome: &TaskOutcome, source_errors: bool) -> VerificationOutcome {
        match outcome {
            TaskOutcome::Cancelled => VerificationOutcome::Cancelled,
            TaskOutcome::Signalled(signal) => {
                VerificationOutcome::Failed(format!("Cargo stopped with signal {signal}"))
            }
            TaskOutcome::Exited(_) if source_errors => VerificationOutcome::SourceErrors,
            TaskOutcome::Exited(0) if self.complete == Some(true) => VerificationOutcome::Passed,
            TaskOutcome::Exited(0) => VerificationOutcome::Incomplete,
            TaskOutcome::Exited(code) => VerificationOutcome::Failed(
                self.error
                    .clone()
                    .unwrap_or_else(|| format!("Cargo exited with status {code}")),
            ),
        }
    }
}

/// The result of one check or build, independent of the Problems table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationOutcome {
    /// Cargo finished without errors.
    Passed,
    /// Compiler diagnostics were found; they are in Problems.
    SourceErrors,
    /// Cargo failed; holds the error it reported or its exit status.
    Failed(String),
    /// Cargo could not be started; holds the reason.
    LaunchFailed(String),
    /// The user stopped the run.
    Cancelled,
    /// Cargo exited successfully but did not report that it finished all work.
    Incomplete,
}

fn short(text: &str) -> String {
    text.chars().take(240).collect()
}
