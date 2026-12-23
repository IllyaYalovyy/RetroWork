//! A click on a Sources node opens its log in the centre.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "tree-selection-opens-log",
    proves: "clicking a tree node changes the centre content",
    start: HeadlessStart::Samples,
    steps: tree_selection_opens_log,
};

fn tree_selection_opens_log(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text(
        "doc.empty",
        "No document is open. Open one from Sources, Projects or Files.",
    )?;
    ui.expect_absent(TAB_AUTH)?;
    ui.checkpoint("start")?;

    let mark = ui.trace_mark()?;
    ui.click(SOURCE_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_selected(SOURCE_AUTH, true)?;
    ui.expect_absent("doc.empty")?;
    ui.expect_text("doc.summary", "12 records")?;
    let snapshot = ui.expect_count("doc.row.", 12)?;
    let first = snapshot.text("doc.row.0").unwrap_or_default();
    if !first.ends_with("INFO\tauth.session\tuser 42 signed in") {
        return Err(format!("unexpected first row: {first:?}"));
    }
    ui.expect_text("status.message", "Opened auth.log (12 records)")?;
    // The document appeared because of pointer input, in that order.
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("document.opened", "logs.source:auth"),
        ],
    )?;
    ui.checkpoint("auth-open")?;

    ui.click(SOURCE_KERNEL)?;
    ui.expect_selected(TAB_KERNEL, true)?;
    ui.expect_selected(TAB_AUTH, false)?;
    ui.expect_selected(SOURCE_AUTH, false)?;
    ui.expect_text("doc.summary", "8 records")?;
    ui.expect_count("doc.row.", 8)?;
    ui.checkpoint("kernel-open")
}
