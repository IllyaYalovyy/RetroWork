//! A failing command reported in the status bar and the Output.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "command-error-is-visible",
    proves: "a failing command reports in the status bar and the Output, and a control used too early only says why",
    start: HeadlessStart::Samples,
    steps: command_error_is_visible,
};

fn command_error_is_visible(ui: &mut Ui<'_>) -> Outcome {
    const REASON: &str = "no log is open; select one in Sources first";
    const FAILURE: &str = "Command `logs.reload` failed: cannot read auth.log";
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-m")?;
    ui.expect_text("status.message", REASON)?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-shift-m")])?;
    let clicked = ui.trace_mark()?;
    ui.click("toolbar.logstats.summarize")?;
    ui.expect_text("status.message", REASON)?;
    ui.expect_trace(clicked, &[("ui.activate", "toolbar.logstats.summarize")])?;
    ui.expect_no_trace(mark, "command.failed")?;

    open_auth(ui)?;
    ui.change_file("sample-workspace/data/auth.log", FileChange::Remove)?;
    ui.click("toolbar.logs.reload")?;
    ui.expect_trace(mark, &[("command.failed", "logs.reload")])?;
    ui.expect_text_contains("status.message", FAILURE)?;
    ui.expect_output_contains(FAILURE)?;
    ui.checkpoint("error-shown")
}
