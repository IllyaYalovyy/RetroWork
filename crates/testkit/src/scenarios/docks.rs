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

/// Brings the tab `tab` of the dock `location` (`left` or `bottom`) into view
/// with the mouse wheel over its row of tabs, and selects it with the pointer.
/// Returns whether it lay partly or wholly outside the dock before the wheel
/// turned.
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
    panes::toggle_on_right(ui, "projects.problems")?;
    let right = ui.visible("dock.right")?.bounds;
    let (x, y) = (right.x, right.y + right.height / 2.);
    ui.drag((x, y), (x - ARRANGED_RIGHT_GAIN, y))?;
    ui.expect_extent(
        "dock.right",
        false,
        default.right.size + ARRANGED_RIGHT_GAIN,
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
        default.right.size + ARRANGED_RIGHT_GAIN,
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

/// Shows the API log below the authentication log, makes the lower group
/// larger from the Window menu and gives the upper group the focus with the
/// authentication log in front.
pub fn arrange_groups(ui: &mut Ui<'_>) -> Outcome {
    choose_for_tab(ui, TAB_API, "split-down", "view.split-down")?;
    ui.expect_selected(&second_api_tab(), true)?;
    expect_axis(ui, false)?;
    choose(ui, "window", "grow-group")?;
    ui.click(TAB_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_selected("doc.group", true)?;
    expect_group_shares(ui)
}

/// Checks the groups [`arrange_groups`] left behind.
pub fn expect_arranged_groups(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_selected(&second_api_tab(), true)?;
    ui.expect_selected("doc.group", true)?;
    ui.expect_selected("doc2.group", false)?;
    expect_axis(ui, false)?;
    expect_group_shares(ui)
}

/// Right-clicks `tab` and chooses `item` of its context menu, which runs
/// `command`.
pub(super) fn choose_for_tab(ui: &mut Ui<'_>, tab: &str, item: &str, command: &str) -> Outcome {
    ui.right_click(tab)?;
    choose_context(ui, "context.tab", item, command)
}

/// Waits until the second group is beside the first, to its right when
/// `right`, or else below it.
pub(super) fn expect_axis(ui: &mut Ui<'_>, right: bool) -> Outcome {
    let what = if right { "on the right" } else { "below" };
    ui.wait_for(&format!("the second group {what}"), |snapshot| {
        let (Some(first), Some(second)) = (snapshot.find("doc.group"), snapshot.find("doc2.group"))
        else {
            return false;
        };
        let (first, second) = (first.bounds, second.bounds);
        if right {
            (second.x - (first.x + first.width)).abs() <= 2. && (second.y - first.y).abs() <= 1.
        } else {
            (second.y - (first.y + first.height)).abs() <= 2. && (second.x - first.x).abs() <= 1.
        }
    })
    .map(drop)
}

/// The id of the tab of the API log in the second group.
fn second_api_tab() -> String {
    format!("doc2{}", &TAB_API["doc".len()..])
}

/// Waits until the upper group takes 40% of the document area.
fn expect_group_shares(ui: &mut Ui<'_>) -> Outcome {
    ui.wait_for("the upper group to take 40% of the area", |snapshot| {
        let (Some(first), Some(second)) = (snapshot.find("doc.group"), snapshot.find("doc2.group"))
        else {
            return false;
        };
        let (first, second) = (first.bounds.height, second.bounds.height);
        (first - 0.4 * (first + second)).abs() <= 1.5
    })
    .map(drop)
}
