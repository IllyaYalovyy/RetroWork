//! Menu items and shortcuts of a data-only package drive a module's command.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "declarative-package-contributions",
    proves: "menu items and shortcuts from a data-only package drive a module's command",
    crates: &["retrowork-logs"],
    start: HeadlessStart::Samples,
    steps: declarative_package_contributions,
};

fn declarative_package_contributions(ui: &mut Ui<'_>) -> Outcome {
    ui.click(SOURCE_API)?;
    ui.expect_text("doc.summary", "15 records")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.filters")?;
    ui.expect_present("menu.filters.errors-only")?;
    ui.checkpoint("filters-menu")?;
    ui.click("menu.filters.errors-only")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "2 of 15 records")?;
    ui.expect_count("doc.row.", 2)?;
    ui.expect_trace(mark, &[("command.executed", "logs.filter.set")])?;

    ui.press("ctrl-2")?;
    ui.expect_text("doc.filter", "level:warn level:error")?;
    ui.expect_text("doc.summary", "4 of 15 records")?;
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "2 of 15 records")?;
    ui.checkpoint("end")
}
