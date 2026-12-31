//! Dock dividers dragged, and docks hidden, shown and reset from the Window menu and the keyboard.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "dock-layout-controls",
    proves: "dragging a dock's divider resizes it within its limits; Window menu items and shortcuts hide, show and reset the docks",
    crates: &["retrowork-git", "retrowork-logs", "retrowork-projects"],
    start: HeadlessStart::Samples,
    steps: dock_layout_controls,
};

/// Resizes both docks with the pointer, hides, shows and resets them with
/// Window menu items and shortcuts, and reads every size from the snapshot.
pub fn dock_layout_controls(ui: &mut Ui<'_>) -> Outcome {
    let (width, height) = ui.window_size()?;
    let default = DockLayout::default();
    let (least_left, most_left) = DockLayout::limits(ViewLocation::Left, width);
    let dock_height = ui.visible("dock.area")?.bounds.height;
    let (least_bottom, most_bottom) = DockLayout::limits(ViewLocation::Bottom, dock_height);

    let left = ui.expect_extent("dock.left", false, default.left.size)?;
    let bottom = ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.checkpoint("docks-at-default-size")?;

    // Dragging a divider moves it with the pointer.
    let mark = ui.trace_mark()?;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + 120., y))?;
    let left = ui.expect_extent("dock.left", false, default.left.size + 120.)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.activate", "dock.left.divider"),
            ("layout.changed", "left"),
        ],
    )?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, y - 100.))?;
    let bottom = ui.expect_extent("dock.bottom", true, default.bottom.size + 100.)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "dock.bottom.divider"),
            ("layout.changed", "bottom"),
        ],
    )?;
    ui.checkpoint("docks-resized")?;

    // Far past either end, a dock stops at its limit.
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (width - 5., y))?;
    let left = ui.expect_extent("dock.left", false, most_left)?;
    // A wide left dock leaves the bottom tabs little room; one of the last is
    // still reachable by scrolling their row. The very last one would start the
    // user's shell.
    if !reach_dock_tab(ui, "bottom", "dock.bottom.tab.sample.counter")? {
        return Err("the bottom dock's tabs fit beside a left dock at its limit".into());
    }
    ui.checkpoint("last-bottom-tab-reached")?;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (2., y))?;
    ui.expect_extent("dock.left", false, least_left)?;
    reach_dock_tab(ui, "left", "dock.left.tab.git.changes")?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, 1.))?;
    let bottom = ui.expect_extent("dock.bottom", true, most_bottom)?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, height - 1.))?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;
    ui.checkpoint("docks-at-their-limits")?;

    // The Window menu hides and shows each dock; the size comes back.
    let mark = ui.trace_mark()?;
    choose(ui, "window", "toggle-left-dock")?;
    ui.expect_absent("dock.left")?;
    ui.expect_absent("dock.left.tab.logs.sources")?;
    ui.expect_text("status.message", "Left Dock hidden")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.window.toggle-left-dock"),
            ("layout.changed", "left 140 hidden"),
        ],
    )?;
    ui.checkpoint("left-dock-hidden")?;
    choose(ui, "window", "toggle-left-dock")?;
    ui.expect_extent("dock.left", false, least_left)?;
    ui.expect_text("status.message", "Left Dock shown")?;
    choose(ui, "window", "toggle-bottom-dock")?;
    ui.expect_absent("dock.bottom")?;
    ui.expect_text("status.message", "Bottom Dock hidden")?;
    choose(ui, "window", "toggle-bottom-dock")?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;

    // The same with shortcuts.
    let mark = ui.trace_mark()?;
    ui.press("ctrl-b")?;
    ui.expect_absent("dock.left")?;
    ui.press("ctrl-j")?;
    ui.expect_absent("dock.bottom")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-b"),
            ("ui.activate", "key.ctrl-b"),
            ("ui.key_down", "ctrl-j"),
            ("ui.activate", "key.ctrl-j"),
        ],
    )?;
    ui.checkpoint("both-docks-hidden")?;
    // Showing a view of a hidden dock shows the dock.
    ui.press("ctrl-4")?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.press("ctrl-b")?;
    ui.expect_extent("dock.left", false, least_left)?;

    // Reset Layout restores the default sizes and shows both docks.
    choose(ui, "window", "reset-layout")?;
    ui.expect_extent("dock.left", false, default.left.size)?;
    ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.expect_text("status.message", "Layout reset")?;
    let left = ui.visible("dock.left")?.bounds;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + 60., y))?;
    ui.expect_extent("dock.left", false, default.left.size + 60.)?;
    ui.press("ctrl-j")?;
    ui.expect_absent("dock.bottom")?;
    ui.press("ctrl-0")?;
    ui.expect_extent("dock.left", false, default.left.size)?;
    ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.expect_trace(
        mark,
        &[("ui.key_down", "ctrl-0"), ("ui.activate", "key.ctrl-0")],
    )?;
    ui.checkpoint("layout-reset")
}
