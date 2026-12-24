//! A failing command reported in the status bar and the Output.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "command-error-is-visible",
    proves: "a failing command reports in the status bar and the Output, and a key pressed too early only says why",
    start: HeadlessStart::Samples,
    steps: command_error_is_visible,
};

fn command_error_is_visible(ui: &mut Ui<'_>) -> Outcome {
    const REASON: &str = "no log is open; select one in Sources first";
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-m")?;
    ui.expect_text("status.message", REASON)?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-shift-m")])?;
    ui.expect_no_trace(mark, "command.failed")?;
    ui.click("toolbar.logstats.summarize")?;
    let message = format!("Command `logstats.summarize` failed: {REASON}");
    ui.expect_text("status.message", &message)?;
    ui.expect_output_contains(&message)?;
    ui.expect_trace(mark, &[("command.failed", "logstats.summarize")])?;
    ui.checkpoint("error-shown")
}
