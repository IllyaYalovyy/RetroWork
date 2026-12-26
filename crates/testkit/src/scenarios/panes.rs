//! Moves views to the right dock and back.

use super::*;

/// The Window menu item whose submenu lists the views for the right dock.
const SHOW_ON_RIGHT: &str = "menu.window.show-on-right";

/// Element id of the tab of `view` in the dock at `location`.
pub(super) fn dock_tab(location: ViewLocation, view: &str) -> String {
    format!("dock.{}.tab.{view}", location.as_str())
}

/// Picks the view `view` in Window > Show on the Right, which moves it there, or
/// back if it is there.
pub fn toggle_on_right(ui: &mut Ui<'_>, view: &str) -> Outcome {
    ui.click("menu.window")?;
    ui.click(SHOW_ON_RIGHT)?;
    let item = format!("{SHOW_ON_RIGHT}.{view}");
    let mark = ui.trace_mark()?;
    ui.click(&item)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.activate", SHOW_ON_RIGHT),
            ("command.executed", "view.show-on-right"),
        ],
    )?;
    ui.expect_absent(&item)?;
    ui.expect_absent(SHOW_ON_RIGHT)
}

/// Picks the view `view`, titled `title`, for the right dock in the command
/// palette with the keyboard alone.
pub(super) fn show_on_right_by_keyboard(ui: &mut Ui<'_>, view: &str, title: &str) -> Outcome {
    let entry = format!("view.show-on-right~{view}");
    search_palette(ui, &format!("Show on the Right {title}"))?;
    expect_first_match(
        ui,
        &entry,
        &format!("Window › Show on the Right: {title}"),
        "",
    )?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    // The command runs in the frame after the palette closes.
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", &palette_item(&entry)),
            ("command.executed", "view.show-on-right"),
        ],
    )?;
    ui.expect_selected(&dock_tab(ViewLocation::Right, view), true)
}
