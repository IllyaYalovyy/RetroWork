//! A plugin's own control operated by pointer, Enter and Space.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "native-plugin-view",
    proves: "a typed plugin renderer handles pointer, Enter and Space through one control",
    crates: &["retrowork-logs"],
    start: HeadlessStart::Samples,
    steps: native_plugin_view,
};

/// Opens the sample counter by bringing its bottom dock tab into view.
pub fn open_native_sample(ui: &mut Ui<'_>) -> Outcome {
    reach_dock_tab(ui, "bottom", "dock.bottom.tab.sample.counter")?;
    ui.expect_text("view.sample.counter.value", "Count: 0")
}

/// Tests an independently rendered plugin control with pointer and keyboard input.
fn native_plugin_view(ui: &mut Ui<'_>) -> Outcome {
    open_native_sample(ui)?;
    ui.click("view.sample.counter.increment")?;
    ui.expect_text("view.sample.counter.value", "Count: 1")?;
    ui.expect_focused("view.sample.counter.increment")?;
    ui.press("enter")?;
    ui.expect_text("view.sample.counter.value", "Count: 2")?;
    ui.press("space")?;
    ui.expect_text("view.sample.counter.value", "Count: 3")?;
    ui.checkpoint("custom-control-updated")
}
