//! A bundled plugin's command run from the toolbar and the keyboard.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "toolbar-and-shortcut-run-plugin-command",
    proves: "a command contributed by a bundled plugin changes the Output from toolbar and keyboard",
    crates: &["retrowork-logs", "retrowork-log-stats"],
    start: HeadlessStart::Samples,
    steps: toolbar_and_shortcut_run_plugin_command,
};

fn toolbar_and_shortcut_run_plugin_command(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_STATISTICS, true)?;

    let mark = ui.trace_mark()?;
    ui.click("toolbar.logstats.summarize")?;
    // The command brings the Output panel forward and writes to it.
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;
    ui.expect_output_contains("Levels: ERROR 3, WARN 2, INFO 6, DEBUG 1")?;
    ui.expect_output_contains("auth.session: 6")?;
    ui.expect_text("status.message", "Summarized 12 records of auth.log")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("command.executed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("summary-by-toolbar")?;

    // Keyboard: clear the Output, then summarize again with the shortcut.
    let mark = ui.trace_mark()?;
    ui.press("ctrl-l")?;
    ui.expect_present("view.output.messages.empty")?;
    ui.expect_text("status.message", "Messages cleared")?;
    ui.press("ctrl-shift-m")?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-l"),
            ("command.executed", "output.clear"),
            ("ui.key_down", "ctrl-shift-m"),
            ("command.executed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("summary-by-shortcut")
}
