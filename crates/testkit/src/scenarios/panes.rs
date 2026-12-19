//! The panes beside the documents: navigation above Outline on the left, and an
//! information pane on the right.

use super::*;

/// Switches, resizes and hides the left panes, and shows bottom panes on the
/// right.
pub const SIDE_PANES: &str = "side-panes";
/// Drops the drag that should resize Outline.
pub const DROPPED_PANE_DIVIDER: &str = "dropped-pointer-resizing-outline";
/// Lands that drag inside Outline, below the divider.
pub const MISAIMED_PANE_DIVIDER: &str = "misaimed-pointer-resizing-outline";

/// The View menu item whose submenu lists the panes for the right dock.
const RIGHT_PANE: &str = "menu.view.right-pane";

/// Element id of the tab of `view` in the dock at `location`.
pub(super) fn dock_tab(location: ViewLocation, view: &str) -> String {
    format!("dock.{}.tab.{view}", location.as_str())
}

/// The views whose tabs are in the dock at `location`, from the left.
fn tabs_at(snapshot: &UiSnapshot, location: ViewLocation) -> Vec<String> {
    let prefix = dock_tab(location, "");
    let mut tabs = snapshot.with_prefix(&prefix);
    tabs.sort_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x));
    (tabs.iter())
        .map(|tab| tab.id[prefix.len()..].to_owned())
        .collect()
}

/// Waits until the dock at `location` has exactly the tabs `views`, from the
/// left.
fn expect_tabs(ui: &mut Ui<'_>, location: ViewLocation, views: &[String]) -> Outcome {
    let what = format!("the {} dock to hold {views:?}", location.as_str());
    ui.wait_for(&what, |snapshot| tabs_at(snapshot, location) == views)
        .map(drop)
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

pub(super) fn side_panes(ui: &mut Ui<'_>) -> Outcome {
    use ViewLocation::{Bottom, Left, LeftLower, Right};
    const SOURCES: &str = "dock.left.tab.logs.sources";
    const CHANGES: &str = "dock.left.tab.git.changes";
    const PROBLEMS: &str = "projects.problems";
    const OUTPUT: &str = "output";
    let default = DockLayout::default();

    // Navigation is above Outline, and nothing is on the right.
    let navigation = [
        "logs.sources",
        "projects.tree",
        "projects.files",
        "git.changes",
    ];
    let navigation = navigation.map(str::to_owned);
    expect_tabs(ui, Left, &navigation)?;
    expect_tabs(ui, LeftLower, &["language-server.outline".to_owned()])?;
    ui.expect_absent("dock.right")?;
    ui.expect_selected(SOURCES, true)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.checkpoint("default-panes")?;

    // The divider between the two left panes gives one what it takes from the
    // other.
    let upper = ui.visible("dock.left")?.bounds;
    let lower = ui.visible("dock.left-lower")?.bounds;
    let height = upper.height + lower.height;
    let mark = ui.trace_mark()?;
    let (x, y) = bottom_divider(&lower);
    ui.drag((x, y), (x, y - 60.))?;
    let taller = default.left_lower.size + 60.;
    ui.expect_extent("dock.left-lower", true, taller)?;
    ui.expect_extent("dock.left", true, height - taller)?;
    ui.expect_trace(mark, &[("ui.activate", "dock.left-lower.divider")])?;

    // Every navigation tab opens with Outline still below it.
    for tab in [FILES_TAB, PROJECTS_TAB, CHANGES] {
        reach_dock_tab(ui, "left", tab)?;
        ui.expect_selected(OUTLINE_TAB, true)?;
    }
    ui.click(OUTLINE_TAB)?;
    ui.expect_selected(CHANGES, true)?;
    ui.checkpoint("changes-above-outline")?;

    // Outline hides alone, and comes back with its size.
    let mark = ui.trace_mark()?;
    choose(ui, "view", "outline")?;
    ui.expect_absent("dock.left-lower")?;
    ui.expect_extent("dock.left", true, height)?;
    ui.expect_selected(CHANGES, true)?;
    ui.expect_trace(mark, &[("layout.changed", "left-lower 300 hidden")])?;
    ui.checkpoint("outline-hidden")?;
    choose(ui, "view", "outline")?;
    ui.expect_extent("dock.left-lower", true, taller)?;

    // A bottom pane goes to the right, and the next one takes its place.
    let bottom = tabs_at(&ui.wait_for("the bottom tabs", |_| true)?, Bottom);
    let without =
        |view: &str| -> Vec<String> { bottom.iter().filter(|tab| *tab != view).cloned().collect() };
    ui.click("menu.view")?;
    ui.click(RIGHT_PANE)?;
    for choice in bottom.iter().map(String::as_str).chain(["none"]) {
        ui.expect_present(&format!("{RIGHT_PANE}.{choice}"))?;
    }
    ui.expect_selected(&format!("{RIGHT_PANE}.none"), true)?;
    ui.checkpoint("right-pane-submenu")?;
    ui.click(&format!("{RIGHT_PANE}.{PROBLEMS}"))?;
    expect_tabs(ui, Right, &[PROBLEMS.to_owned()])?;
    expect_tabs(ui, Bottom, &without(PROBLEMS))?;
    let right = ui.expect_extent("dock.right", false, default.right_width)?;
    ui.expect_extent("dock.left", false, default.left.size)?;
    ui.click(&dock_tab(Right, PROBLEMS))?;
    ui.checkpoint("problems-on-the-right")?;

    let mark = ui.trace_mark()?;
    let (x, y) = (right.x, right.y + right.height / 2.);
    ui.drag((x, y), (x - 70., y))?;
    let wider = default.right_width + 70.;
    ui.expect_extent("dock.right", false, wider)?;
    ui.expect_trace(mark, &[("ui.activate", "dock.right.divider")])?;
    ui.expect_extent("dock.left", false, default.left.size)?;

    choose_right_pane_by_keyboard(ui, OUTPUT, "Output")?;
    expect_tabs(ui, Right, &[OUTPUT.to_owned()])?;
    expect_tabs(ui, Bottom, &without(OUTPUT))?;
    ui.expect_extent("dock.right", false, wider)?;
    // A command that shows it finds it there.
    choose(ui, "help", "list-modules")?;
    ui.expect_output_contains("retrowork.logs 0.1.0")?;
    ui.expect_selected(&dock_tab(Right, OUTPUT), true)?;
    ui.click(&dock_tab(Right, OUTPUT))?;
    ui.checkpoint("output-on-the-right")?;

    choose_right_pane(ui, "none")?;
    ui.expect_absent("dock.right")?;
    expect_tabs(ui, Bottom, &bottom)?;

    // Reset Layout returns every pane to its place and size, and puts the
    // first tab of every dock in front again.
    choose_right_pane(ui, PROBLEMS)?;
    ui.expect_extent("dock.right", false, wider)?;
    choose(ui, "view", "outline")?;
    ui.expect_absent("dock.left-lower")?;
    ui.click(BOTTOM_RECORD)?;
    ui.expect_selected(BOTTOM_RECORD, true)?;
    ui.expect_selected(CHANGES, true)?;
    ui.checkpoint("before-reset")?;
    choose(ui, "view", "reset-layout")?;
    ui.expect_absent("dock.right")?;
    ui.expect_extent("dock.left-lower", true, default.left_lower.size)?;
    expect_tabs(ui, Left, &navigation)?;
    expect_tabs(ui, Bottom, &bottom)?;
    ui.expect_selected(SOURCES, true)?;
    ui.expect_selected(OUTLINE_TAB, true)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.checkpoint("panes-reset")?;

    // It does so when only the tabs in front have changed.
    ui.click(FILES_TAB)?;
    ui.expect_selected(FILES_TAB, true)?;
    ui.click(BOTTOM_RECORD)?;
    ui.expect_selected(BOTTOM_RECORD, true)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-0")?;
    ui.expect_selected(SOURCES, true)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-0"),
            ("view.activated", "logs.sources"),
            ("view.activated", "output"),
        ],
    )
}
