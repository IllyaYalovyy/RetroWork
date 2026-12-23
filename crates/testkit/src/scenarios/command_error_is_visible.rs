//! A failing command reported in the status bar and the Output.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "command-error-is-visible",
    proves: "a failing command reports in the status bar and the Output",
    start: HeadlessStart::Samples,
    steps: command_error_is_visible,
};

fn command_error_is_visible(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-m")?;
    let message =
        "Command `logstats.summarize` failed: no log is open; select one in Sources first";
    ui.expect_text("status.message", message)?;
    ui.expect_output_contains(message)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-shift-m"),
            ("command.failed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("error-shown")
}
