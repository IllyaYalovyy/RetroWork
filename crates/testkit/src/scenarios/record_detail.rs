//! A selected table row shown in the bottom dock.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "record-detail",
    proves: "selecting a table row shows the record in the bottom dock",
    crates: &["retrowork-logs"],
    start: HeadlessStart::Samples,
    steps: record_detail,
};

fn record_detail(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click("doc.row.4")?;
    ui.expect_selected("doc.row.4", true)?;
    ui.expect_selected(BOTTOM_RECORD, true)?;
    ui.expect_text("view.logs.record.prop.level", "ERROR")?;
    ui.expect_text("view.logs.record.prop.component", "auth.db")?;
    ui.expect_text(
        "view.logs.record.prop.message",
        "connection refused (attempt 1)",
    )?;
    ui.checkpoint("row-selected")?;

    ui.click("doc.row.0")?;
    ui.expect_selected("doc.row.4", false)?;
    ui.expect_text("view.logs.record.prop.message", "user 42 signed in")?;

    // A selection that the filter removes is dropped, not left dangling.
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    ui.expect_present("view.logs.record.empty")
}
