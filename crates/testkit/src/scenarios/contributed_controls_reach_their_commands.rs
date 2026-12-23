//! The remaining contributed menu items, toolbar buttons, shortcuts and dock tabs.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "contributed-controls-reach-their-commands",
    proves: "the remaining menu items, toolbar buttons, shortcuts and dock tabs do what they say",
    start: HeadlessStart::Samples,
    steps: contributed_controls_reach_their_commands,
};

/// Covers the contributed controls the workflow scenarios above do not
/// touch. The end-to-end runner fails when a control is operated by no
/// scenario, so a new menu item, button, shortcut or panel needs a line here
/// or in a workflow scenario, with an assertion on what it visibly does.
fn contributed_controls_reach_their_commands(ui: &mut Ui<'_>) -> Outcome {
    ui.click("dock.left.tab.logs.sources")?;
    ui.expect_selected("dock.left.tab.logs.sources", true)?;
    open_auth(ui)?;

    // View > Focus Filter, then the three ways to change or clear a filter.
    choose(ui, "view", "focus-filter")?;
    ui.expect_focused("doc.filter")?;
    ui.type_text("token")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    choose(ui, "filters", "clear")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;
    choose(ui, "filters", "warnings-and-errors")?;
    ui.expect_text("doc.filter", "level:warn level:error")?;
    ui.expect_text("doc.summary", "5 of 12 records")?;
    ui.click("toolbar.logs.clear-filter")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;

    // Reload from the menu and with F5; each reports in the Output.
    choose(ui, "view", "clear-output")?;
    ui.expect_present("view.output.empty")?;
    choose(ui, "view", "reload-log")?;
    ui.expect_text("status.message", "Reloaded auth.log (12 records)")?;
    ui.expect_count("view.output.line.", 1)?;
    ui.press("f5")?;
    ui.expect_count("view.output.line.", 2)?;
    ui.expect_text("view.output.line.1", "Reloaded auth.log (12 records)")?;

    // Tools > Summarize Levels is the menu route to the plugin command.
    choose(ui, "tools", "summarize-levels")?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;

    // Three ways to bring the Output panel forward.
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    choose(ui, "view", "output")?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click(BOTTOM_RECORD)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    ui.press("ctrl-4")?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.click(BOTTOM_OUTPUT)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_selected(BOTTOM_STATISTICS, false)?;

    // Two ways to close the active document.
    ui.click(SOURCE_API)?;
    ui.expect_selected(TAB_API, true)?;
    ui.press("ctrl-w")?;
    ui.expect_absent(TAB_API)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("status.message", "Closed api.log")?;
    choose(ui, "file", "close-document")?;
    ui.expect_absent(TAB_AUTH)?;
    ui.expect_present("doc.empty")?;
    ui.checkpoint("end")
}
