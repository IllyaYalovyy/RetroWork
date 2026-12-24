//! Dock dividers, dock tabs out of view and a layout arranged to be
//! restored.

use super::*;

/// The button after the tabs of the bottom dock, which lists all its views.
pub const ALL_PANELS: &str = "dock.bottom.more";

/// The edge between the left dock and the documents, as a point to press on.
pub(super) fn left_divider(dock: &Rect) -> (f32, f32) {
    (dock.x + dock.width, dock.y + dock.height / 2.)
}

/// The edge between the documents and the bottom dock, as a point to press on.
pub(super) fn bottom_divider(dock: &Rect) -> (f32, f32) {
    (dock.x + dock.width / 2., dock.y)
}

/// Opens `view` in the bottom dock with the button after its tabs.
pub(super) fn open_panel(ui: &mut Ui<'_>, view: &str) -> Outcome {
    let item = format!("{ALL_PANELS}.{view}");
    ui.click(ALL_PANELS)?;
    ui.click(&item)?;
    ui.expect_absent(&item)?;
    ui.expect_selected(&panes::dock_tab(ViewLocation::Bottom, view), true)
}

/// Brings the last tab of the dock `location` (`left` or `bottom`) into
/// view with the mouse wheel over its row of tabs, and selects it with the
/// pointer. Returns whether the tab lay partly or wholly outside the dock
/// before the wheel turned.
pub(super) fn reach_last_tab(ui: &mut Ui<'_>, location: &str) -> Outcome<bool> {
    let prefix = format!("dock.{location}.tab.");
    let snapshot = ui.wait_for("the tabs of the dock", |snapshot| {
        !snapshot.with_prefix(&prefix).is_empty()
    })?;
    let last = snapshot
        .with_prefix(&prefix)
        .last()
        .map(|tab| tab.id.clone());
    let last = last.expect("the condition checked for tabs");
    reach_dock_tab(ui, location, &last)
}

pub(super) fn reach_dock_tab(ui: &mut Ui<'_>, location: &str, tab: &str) -> Outcome<bool> {
    let dock = ui.visible(&format!("dock.{location}"))?.bounds;
    let drawn = ui.wait_for(&format!("`{tab}` to be drawn"), |snapshot| {
        snapshot.find(tab).is_some()
    })?;
    let mut node = drawn
        .find(tab)
        .expect("the condition found the tab")
        .clone();
    let fits = |node: &retrowork_workbench::semantics::UiNode| {
        node.visible
            .is_some_and(|seen| seen.width >= node.bounds.width - 0.5)
    };
    let clipped = !fits(&node);
    let strip = (dock.x + dock.width / 2., dock.y + 12.);
    let direction = if node.bounds.x < dock.x { -1 } else { 1 };
    while !fits(&node) {
        if node.bounds.width > dock.width {
            return Err(format!("`{tab}` is wider than the dock"));
        }
        let previous = node.bounds.x;
        ui.scroll_at(strip, direction * 3)?;
        let moved = ui.wait_for(&format!("`{tab}` to scroll into the dock"), |snapshot| {
            snapshot.find(tab).is_some_and(|node| {
                fits(node) || (node.bounds.x - previous) * (direction as f32) < -0.5
            })
        })?;
        node = moved
            .find(tab)
            .expect("the condition found the tab")
            .clone();
    }
    ui.click(tab)?;
    ui.expect_selected(tab, true)?;
    Ok(clipped)
}

/// How far [`arrange_docks`] drags each divider.
const ARRANGED_LEFT_GAIN: f32 = 90.;

const ARRANGED_BOTTOM_GAIN: f32 = 60.;

const ARRANGED_LOWER_GAIN: f32 = 40.;

const ARRANGED_RIGHT_GAIN: f32 = 30.;

/// Leaves the docks the way [`expect_arranged_docks`] looks for after a
/// restart: every dock made larger with the pointer, Problems in the right dock,
/// Projects in front on the left, and then Outline and the left dock hidden.
pub fn arrange_docks(ui: &mut Ui<'_>) -> Outcome {
    let default = DockLayout::default();
    ui.click(PROJECTS_TAB)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    let left = ui.visible("dock.left")?.bounds;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + ARRANGED_LEFT_GAIN, y))?;
    ui.expect_extent("dock.left", false, default.left.size + ARRANGED_LEFT_GAIN)?;
    let bottom = ui.visible("dock.bottom")?.bounds;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, y - ARRANGED_BOTTOM_GAIN))?;
    ui.expect_extent(
        "dock.bottom",
        true,
        default.bottom.size + ARRANGED_BOTTOM_GAIN,
    )?;
    panes::choose_right_pane(ui, "projects.problems")?;
    let right = ui.visible("dock.right")?.bounds;
    let (x, y) = (right.x, right.y + right.height / 2.);
    ui.drag((x, y), (x - ARRANGED_RIGHT_GAIN, y))?;
    ui.expect_extent(
        "dock.right",
        false,
        default.right_width + ARRANGED_RIGHT_GAIN,
    )?;
    let lower = ui.visible("dock.left-lower")?.bounds;
    let (x, y) = bottom_divider(&lower);
    ui.drag((x, y), (x, y - ARRANGED_LOWER_GAIN))?;
    ui.expect_extent(
        "dock.left-lower",
        true,
        default.left_lower.size + ARRANGED_LOWER_GAIN,
    )?;
    toggle_outline_by_shortcut(ui, false)?;
    ui.press("ctrl-b")?;
    ui.expect_absent("dock.left")
}

/// Checks the layout [`arrange_docks`] left behind: the pane on the right, the
/// sizes, the hidden left panes and the view in front.
pub fn expect_arranged_docks(ui: &mut Ui<'_>) -> Outcome {
    let default = DockLayout::default();
    ui.expect_absent("dock.left")?;
    ui.expect_extent(
        "dock.bottom",
        true,
        default.bottom.size + ARRANGED_BOTTOM_GAIN,
    )?;
    ui.expect_extent(
        "dock.right",
        false,
        default.right_width + ARRANGED_RIGHT_GAIN,
    )?;
    let problems = panes::dock_tab(ViewLocation::Right, "projects.problems");
    ui.click(&problems)?;
    ui.expect_selected(&problems, true)?;
    ui.expect_absent(PROBLEMS_TAB)?;
    ui.press("ctrl-b")?;
    ui.expect_extent("dock.left", false, default.left.size + ARRANGED_LEFT_GAIN)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    ui.expect_absent("dock.left-lower")?;
    toggle_outline_by_shortcut(ui, true)?;
    ui.expect_extent(
        "dock.left-lower",
        true,
        default.left_lower.size + ARRANGED_LOWER_GAIN,
    )?;
    ui.expect_selected(PROJECTS_TAB, true)
}
