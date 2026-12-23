//! Chooses the view the right pane shows.

use super::*;

/// The View menu item whose submenu lists the panes for the right dock.
const RIGHT_PANE: &str = "menu.view.right-pane";

/// Element id of the tab of `view` in the dock at `location`.
pub(super) fn dock_tab(location: ViewLocation, view: &str) -> String {
    format!("dock.{}.tab.{view}", location.as_str())
}

/// Picks `choice`, the id of a view or `none`, in View > Right Pane.
pub fn choose_right_pane(ui: &mut Ui<'_>, choice: &str) -> Outcome {
    ui.click("menu.view")?;
    ui.click(RIGHT_PANE)?;
    let item = format!("{RIGHT_PANE}.{choice}");
    let mark = ui.trace_mark()?;
    ui.click(&item)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.activate", RIGHT_PANE),
            ("command.executed", "view.right-pane"),
        ],
    )?;
    ui.expect_absent(&item)?;
    ui.expect_absent(RIGHT_PANE)
}

/// Picks the view `view`, titled `title`, for the right dock in the command
/// palette with the keyboard alone.
pub(super) fn choose_right_pane_by_keyboard(ui: &mut Ui<'_>, view: &str, title: &str) -> Outcome {
    let entry = format!("view.right-pane~{view}");
    search_palette(ui, &format!("Right Pane {title}"))?;
    expect_first_match(ui, &entry, &format!("View › Right Pane: {title}"), "")?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    // The command runs in the frame after the palette closes.
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", &palette_item(&entry)),
            ("command.executed", "view.right-pane"),
        ],
    )?;
    ui.expect_selected(&dock_tab(ViewLocation::Right, view), true)
}
