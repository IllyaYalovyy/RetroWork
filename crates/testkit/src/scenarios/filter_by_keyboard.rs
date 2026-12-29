//! The record filter reached and typed into from the keyboard.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "filter-by-keyboard",
    proves: "a shortcut moves focus to the filter and typed text filters the records",
    crates: &["retrowork-logs", "retrowork-log-stats"],
    start: HeadlessStart::Samples,
    steps: filter_by_keyboard,
};

fn filter_by_keyboard(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(BOTTOM_STATISTICS)?;

    ui.press("ctrl-f")?;
    ui.expect_focused("doc.filter")?;
    ui.type_text("level:error")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    let snapshot = ui.expect_count("doc.row.", 3)?;
    for row in snapshot.with_prefix("doc.row.") {
        let cells = row.value.as_deref().unwrap_or_default();
        if !cells.contains("\tERROR\t") {
            return Err(format!("row {} is not an error: {cells:?}", row.id));
        }
    }
    // Another plugin's view sees the same filtered records.
    ui.expect_text("view.logstats.statistics.prop.shown", "3 of 12")?;
    ui.checkpoint("errors-only")?;

    // Typing continues where the caret is.
    ui.type_text(" db")?;
    ui.expect_text("doc.filter", "level:error db")?;
    ui.expect_text("doc.summary", "2 of 12 records")?;
    ui.expect_count("doc.row.", 2)?;

    // Backspace edits the field like any text field.
    ui.press("backspace")?;
    ui.press("backspace")?;
    ui.press("backspace")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;

    // A shortcut clears the filter while the field has focus.
    ui.press("ctrl-alt-f")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;
    ui.expect_count("doc.row.", 12)?;

    // A malformed query shows nothing and says why.
    ui.press("ctrl-f")?;
    ui.type_text("level:eror")?;
    ui.expect_text_contains("doc.summary", "Filter problem: unknown level `eror`")?;
    ui.expect_count("doc.row.", 0)?;
    ui.expect_present("doc.empty")?;
    ui.checkpoint("filter-problem")
}
