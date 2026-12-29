//! Menus opened, run and closed by pointer and Escape.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "menu-by-pointer",
    proves: "menus open, run their command, close on Escape, and occlude what is under them",
    crates: &["retrowork-logs"],
    start: HeadlessStart::Samples,
    steps: menu_by_pointer,
};

fn menu_by_pointer(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_absent("menu.help.list-modules")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.help")?;
    ui.expect_selected("menu.help", true)?;
    ui.expect_present("menu.help.list-modules")?;
    ui.checkpoint("menu-open")?;
    ui.click("menu.help.list-modules")?;
    ui.expect_absent("menu.help.list-modules")?;
    ui.expect_selected("menu.help", false)?;
    ui.expect_output_contains("retrowork.logs 0.1.0 [bundled] active")?;
    ui.expect_output_contains("sample.workspace 0.1.0 [declarative] active")?;
    ui.expect_text_contains("status.message", "Listed ")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.mouse_down", ""),
            ("command.executed", "workbench.list-modules"),
        ],
    )?;
    ui.checkpoint("modules-listed")?;

    // Escape closes an open menu without running anything.
    let mark = ui.trace_mark()?;
    ui.click("menu.file")?;
    ui.expect_present("menu.file.exit")?;
    ui.press("escape")?;
    ui.expect_absent("menu.file.exit")?;
    ui.expect_no_trace(mark, "command.executed")?;

    // An open menu covers the toolbar: a click at a toolbar button's position
    // must close the menu and must not run the button's command. This only
    // holds if clicks go through real hit testing.
    // (Reload is the leftmost button, well clear of the Help popup itself.)
    let button = ui.visible("toolbar.logs.reload")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.help")?;
    ui.expect_present("menu.help.list-modules")?;
    let (x, y) = button.visible.expect("the button is visible").center();
    ui.click_at(x, y)?;
    ui.expect_absent("menu.help.list-modules")?;
    ui.expect_no_trace(mark, "ui.activate")?;
    // With the menu closed the same position does reach the button, which
    // says that no log is open.
    ui.click_at(x, y)?;
    ui.expect_trace(mark, &[("ui.activate", "toolbar.logs.reload")])?;
    ui.expect_text_contains("status.message", "no log is open")
}
