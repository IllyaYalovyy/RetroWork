//! Document tabs, bottom panels, tab close and tree folders by pointer.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "tabs-and-panels-switch",
    proves: "document tabs, bottom panels, tab close and tree folders respond to clicks",
    crates: &["retrowork-logs", "retrowork-log-stats"],
    start: HeadlessStart::Samples,
    steps: tabs_and_panels_switch,
};

fn tabs_and_panels_switch(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(SOURCE_API)?;
    ui.expect_selected(TAB_API, true)?;
    ui.expect_text("doc.summary", "15 records")?;

    ui.click(TAB_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_selected(TAB_API, false)?;
    ui.expect_text("doc.summary", "12 records")?;
    ui.expect_text_contains("doc.row.0", "user 42 signed in")?;

    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_output_contains("Opened api.log (15 records)")?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_STATISTICS, true)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    ui.expect_text("view.logstats.statistics.prop.shown", "12 of 12")?;
    ui.expect_text("view.logstats.statistics.prop.error", "3")?;
    ui.expect_absent("view.output.messages.line.0")?;
    ui.checkpoint("statistics-panel")?;
    // The panel follows the active document.
    ui.click(TAB_API)?;
    ui.expect_text("view.logstats.statistics.prop.shown", "15 of 15")?;
    ui.click(BOTTOM_RECORD)?;
    ui.expect_present("view.logs.record.empty")?;

    // Closing a tab activates its neighbour.
    ui.click("doc.tab.logs.source:api.close")?;
    ui.expect_absent(TAB_API)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("doc.summary", "12 records")?;

    // Tree folders collapse and expand.
    ui.click("view.logs.sources.node.group:system")?;
    ui.expect_absent(SOURCE_KERNEL)?;
    ui.expect_text("view.logs.sources.node.group:system", "collapsed")?;
    ui.click("view.logs.sources.node.group:system")?;
    ui.expect_present(SOURCE_KERNEL)?;
    ui.checkpoint("end")
}
