//! Build, run and test with named Cargo configurations, and the test results.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "cargo-configuration-and-test-results",
    proves: "Test Results lists each test with its state, shows what the failed one printed beside the list and opens the place of its failure; reruns by menu and keyboard keep the tested package; a feature added to Release in the configurations dialog and chosen in the Run menu makes Test pass; Rerun Last on the toolbar repeats that in Release while Debug is active; a run configuration created, renamed, duplicated and deleted in the dialog passes arguments and a machine-local environment value to Run with Debug pinned; the Run menu and the toolbar selectors switch run and build configurations; Stop keeps finished results and names what is missing",
    crates: &["retrowork-cargo", "retrowork-editor", "retrowork-projects"],
    run: NativeRun::Fresh(cargo_configuration_and_test_results),
    checkpoints: &[
        "configurations",
        "test-failed",
        "failure-opened",
        "failed-test-rerun",
        "configured",
        "run-menu-choices",
        "configured-tests-passed",
        "rerun-last",
        "argument-input",
        "run-configuration",
        "arguments-reached-program",
        "renamed-duplicated-deleted",
        "test-run-stopped",
        "final",
    ],
};

/// Element id of the Test Results tab in the bottom dock.
pub const TEST_RESULTS_TAB: &str = "dock.bottom.tab.projects.tests";

/// Element id of the button that closes the configurations dialog.
const CONFIGURATIONS_CLOSE: &str = "dialog.projects.configurations.close";

/// Element id of the first row of Test Results, which stands for the whole run.
const TEST_RUN: &str = "view.projects.tests.node.run";

const TEST_ITEM: &str = "view.projects.tests.node.";

/// Start of the element ids of the lines beside the results.
const TEST_OUTPUT: &str = "view.projects.tests.text.line.";

/// Element id of a row in the configurations dialog.
fn configuration(row: &str) -> String {
    format!("view.projects.configurations.node.{row}")
}

/// Element id of a value of the configuration that the dialog shows.
fn configuration_field(field: &str) -> String {
    format!("view.projects.configurations.field.{field}")
}

/// Element id of a button of the configurations dialog.
fn configuration_button(action: &str) -> String {
    format!("view.projects.configurations.button.{action}")
}

/// Waits for a Test Results item labelled `label` and returns its id.
fn test_item(ui: &mut Ui<'_>, label: &str) -> Outcome<String> {
    let snapshot = ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(&format!("a Test Results item {label:?}"), |snapshot| {
            (snapshot.with_prefix(TEST_ITEM).iter()).any(|item| item.label == label)
        })
    })?;
    Ok((snapshot.with_prefix(TEST_ITEM).into_iter())
        .find(|item| item.label == label)
        .expect("the condition found it")
        .id
        .clone())
}

/// Types `text` over the value `field` in the configurations dialog.
fn type_configuration(ui: &mut Ui<'_>, field: &str, text: &str) -> Outcome {
    let field = configuration_field(field);
    ui.click(&field)?;
    ui.expect_focused(&field)?;
    ui.press("ctrl-a")?;
    ui.type_text(text)
}

/// Opens toolbar selector `selector` with the pointer, picks its choice
/// `choice`, and waits until the selector shows `label`.
fn pick(ui: &mut Ui<'_>, selector: &str, choice: &str, label: &str) -> Outcome {
    let item = format!("{selector}.{choice}");
    ui.click(selector)?;
    let mark = ui.trace_mark()?;
    ui.click(&item)?;
    ui.expect_absent(&item)?;
    ui.expect_text(selector, label)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", selector), ("configuration.selected", label)],
    )
}

/// Closes the configurations dialog with its Close button.
fn close_configurations(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(CONFIGURATIONS_CLOSE)?;
    ui.expect_absent(CONFIGURATIONS_CLOSE)?;
    ui.expect_trace(mark, &[("view.closed", "projects.configurations")])
}

fn cargo_configuration_and_test_results(ui: &mut Ui<'_>) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    configure_cargo_and_inspect_tests(ui)
}

/// With the `workspace` fixture open as the only project, inspects each
/// test in Test Results and configures Cargo actions with build and run
/// configurations through the toolbar selectors, the Run menu and the
/// configurations dialog.
pub fn configure_cargo_and_inspect_tests(ui: &mut Ui<'_>) -> Outcome {
    // Every Cargo project starts with Debug; Run runs the selected target.
    ui.expect_text(BUILD_SELECTOR, "Debug")?;
    ui.expect_text(RUN_SELECTOR, "Selection: workspace")?;
    ui.checkpoint("configurations")?;

    // The rows of a whole result need more room than the dock has at first.
    let bottom = ui.visible("dock.bottom")?.bounds;
    let (x, y) = docks::bottom_divider(&bottom);
    ui.drag((x, y), (x, y - 150.))?;
    ui.expect_extent("dock.bottom", true, bottom.height + 150.)?;

    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:checks"))?;
    ui.expect_selected(&project_node("unit:checks"), true)?;
    ui.press("alt-f6")?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    expect_label(ui, TEST_RUN, "Test checks: 1 failed, 1 passed [failed]")?;
    test_item(ui, "tests::answer_is_positive [passed]")?;
    // The first failure is selected, and what it printed is beside the list.
    let failed = test_item(ui, "tests::answer_is_forty_two [failed]")?;
    ui.expect_selected(&failed, true)?;
    let reason = "assertion `left == right` failed";
    ui.wait_for("the reason of the failure", |snapshot| {
        let lines = snapshot.with_prefix(TEST_OUTPUT);
        lines.iter().any(|line| line.label == reason)
    })?;
    ui.checkpoint("test-failed")?;

    // The place of the failure opens in the editor.
    ui.double_click(&failed)?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "lib.rs" {
        return Err(format!("expected lib.rs to open, got {title:?}"));
    }
    ui.expect_text_contains("doc.position", "Ln 14, Col 9")?;
    ui.checkpoint("failure-opened")?;

    // Rerunning stays in the tested package although Projects selects
    // another, and runs only the failure's target.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:app"))?;
    ui.expect_selected(&project_node("unit:app"), true)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-failed-tests")?;
    expect_label(ui, TEST_RUN, "Test lib checks: 1 failed [failed]")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.rerun-failed-tests"),
            ("command.executed", "projects.rerun-failed-tests"),
            (
                "task.started",
                "cargo test -p checks --lib --profile=dev --message-format=json-diagnostic-rendered-ansi --color=always -- tests::answer_is_forty_two --exact",
            ),
            ("task.finished", "Test lib checks: failed (exit code 101)"),
        ],
    )?;
    ui.click(TEST_RESULTS_TAB)?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-shift-f6"),
            ("command.executed", "projects.rerun-failed-tests"),
            ("task.started", "-- tests::answer_is_forty_two --exact"),
            ("task.finished", "Test lib checks: failed (exit code 101)"),
        ],
    )?;
    expect_label(ui, TEST_RUN, "Test lib checks: 1 failed [failed]")?;
    ui.checkpoint("failed-test-rerun")?;

    // The dialog adds the feature that fixes the test to Release.
    let mark = ui.trace_mark()?;
    ui.press("alt-shift-f10")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "alt-shift-f10"),
            ("command.executed", "projects.edit-configurations"),
            ("dialog.opened", "projects.configurations"),
        ],
    )?;
    expect_label(ui, &configuration("b/Debug"), "Debug [active]")?;
    ui.click(&configuration("b/Release"))?;
    let feature = configuration_field("set/features.0");
    ui.click(&feature)?;
    ui.expect_text(&feature, "on")?;
    ui.checkpoint("configured")?;
    close_configurations(ui)?;

    // The Run menu makes Release active; Test uses it.
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.expect_text("menu.run.build-configuration", "Debug")?;
    ui.click("menu.run.run-configuration")?;
    ui.expect_present("menu.run.run-configuration.selected-target")?;
    ui.click("menu.run.build-configuration")?;
    ui.expect_present("menu.run.build-configuration.Release")?;
    ui.checkpoint("run-menu-choices")?;
    ui.click("menu.run.build-configuration.Release")?;
    ui.expect_text(BUILD_SELECTOR, "Release")?;
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:checks"))?;
    ui.click("toolbar.projects.test")?;
    expect_label(ui, TEST_RUN, "Test checks: 2 passed [passed]")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.build-configuration"),
            ("configuration.selected", "Build configuration: Release"),
            ("ui.activate", "toolbar.projects.test"),
            (
                "task.started",
                "cargo test -p checks --release --features=checks/fixed --no-fail-fast --message-format=json-diagnostic-rendered-ansi --color=always",
            ),
        ],
    )?;
    ui.checkpoint("configured-tests-passed")?;

    // One click repeats them in Release, although Debug is active by then.
    pick(ui, BUILD_SELECTOR, "Debug", "Debug")?;
    let mark = ui.trace_mark()?;
    ui.click("toolbar.projects.rerun-last")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "toolbar.projects.rerun-last"),
            ("task.started", "cargo test -p checks --release"),
            ("task.finished", "Test checks: succeeded"),
        ],
    )?;
    expect_label(ui, TEST_RUN, "Test checks: 2 passed [passed]")?;
    ui.checkpoint("rerun-last")?;
    pick(ui, BUILD_SELECTOR, "Release", "Release")?;

    // Rerun Tests by keyboard runs only the selected test.
    let passed = test_item(ui, "tests::answer_is_positive [passed]")?;
    ui.click(&passed)?;
    ui.expect_selected(&passed, true)?;
    let mark = ui.trace_mark()?;
    ui.press("shift-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "shift-f6"),
            ("command.executed", "projects.rerun-tests"),
            (
                "task.started",
                "--lib --release --features=checks/fixed --message-format=json-diagnostic-rendered-ansi --color=always -- tests::answer_is_positive --exact",
            ),
            ("task.finished", "Test lib checks: succeeded"),
        ],
    )?;
    expect_label(ui, TEST_RUN, "Test lib checks: 1 passed [passed]")?;

    // With the summary selected, Rerun Tests repeats the whole last run.
    ui.click(TEST_RUN)?;
    ui.expect_selected(TEST_RUN, true)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-tests")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.rerun-tests"),
            ("command.executed", "projects.rerun-tests"),
            (
                "task.started",
                "--lib --release --features=checks/fixed --message-format=json-diagnostic-rendered-ansi --color=always -- tests::answer_is_positive --exact",
            ),
            ("task.finished", "Test lib checks: succeeded"),
        ],
    )?;
    expect_label(ui, TEST_RUN, "Test lib checks: 1 passed [passed]")?;

    // A run configuration of the selected target passes program arguments
    // and an environment value of this machine, with Debug pinned.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("target:slow:bin:slow"))?;
    ui.expect_selected(&project_node("target:slow:bin:slow"), true)?;
    ui.click("menu.run")?;
    ui.click("menu.run.edit-configurations")?;
    ui.click(&configuration_button("new-run"))?;
    ui.expect_selected(&configuration("r/slow"), true)?;
    ui.expect_focused(&configuration_field("name"))?;
    // A text applies when its field is left. Values of this computer stay
    // covered.
    type_configuration(ui, "arguments", "--greeting \"two words\"")?;
    ui.checkpoint("argument-input")?;
    type_configuration(ui, "local-environment", "SLOW_GREETING=hello")?;
    ui.expect_text(&configuration_field("arguments"), "--greeting 'two words'")?;
    ui.press("enter")?;
    ui.expect_text(&configuration_field("local-environment"), "hidden")?;
    let build = configuration_field("build");
    ui.click(&build)?;
    ui.click(&format!("{build}.1"))?;
    ui.expect_text(&build, "Debug")?;
    ui.click(&configuration_button("use"))?;
    expect_label(ui, &configuration("r/slow"), "slow [active]")?;
    ui.checkpoint("run-configuration")?;
    close_configurations(ui)?;
    ui.expect_text(RUN_SELECTOR, "slow")?;

    // Run launches the run configuration whatever Projects selects.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:app"))?;
    ui.press("f6")?;
    // The program prints what it was given before its first tick.
    expect_build_line(ui, "tick ")?;
    ui.press("ctrl-f2")?;
    expect_task(ui, "Run bin slow: cancelled")?;
    expect_stopped_output(
        ui,
        &[
            "Configuration: Debug (run configuration slow)",
            "SLOW_GREETING=<value on this machine>",
            "cargo run -p slow --bin slow --profile=dev -- --greeting 'two words'",
            "arguments: --greeting | two words",
            "greeting: hello",
        ],
    )?;
    ui.checkpoint("arguments-reached-program")?;

    // The dialog renames, duplicates and deletes run configurations.
    ui.press("alt-shift-f10")?;
    type_configuration(ui, "name", "Slow greeting")?;
    ui.press("enter")?;
    let renamed = configuration("r/Slow greeting");
    expect_label(ui, &renamed, "Slow greeting [active]")?;
    ui.click(&configuration_button("duplicate"))?;
    let copy = configuration("r/Slow greeting copy");
    ui.expect_selected(&copy, true)?;
    ui.click(&configuration_button("delete"))?;
    ui.expect_absent(&copy)?;
    ui.checkpoint("renamed-duplicated-deleted")?;
    close_configurations(ui)?;
    ui.expect_text(RUN_SELECTOR, "Slow greeting")?;

    // The Run menu and the toolbar selectors switch run configurations; the
    // build selector goes back to Debug.
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.expect_text("menu.run.run-configuration", "Slow greeting")?;
    ui.click("menu.run.run-configuration")?;
    ui.click("menu.run.run-configuration.selected-target")?;
    ui.expect_text(RUN_SELECTOR, "Selection: app (workspace)")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.run-configuration"),
            (
                "configuration.selected",
                "Run configuration follows the selection: app (workspace)",
            ),
        ],
    )?;
    pick(ui, RUN_SELECTOR, "Slow greeting", "Slow greeting")?;
    ui.click(RUN_SELECTOR)?;
    ui.click(&format!("{RUN_SELECTOR}.selected-target"))?;
    ui.expect_text(RUN_SELECTOR, "Selection: app (workspace)")?;
    pick(ui, BUILD_SELECTOR, "Debug", "Debug")?;

    // Stopping a test run keeps finished results and names what is missing.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:slow"))?;
    ui.expect_selected(&project_node("unit:slow"), true)?;
    ui.press("alt-f6")?;
    test_item(ui, "finishes_quickly [passed]")?;
    ui.click("toolbar.projects.stop")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test slow: stopped \u{b7} 1 passed \u{b7} 1 without a result [no result]",
    )?;
    test_item(
        ui,
        "waits: slow \u{b7} tests/waits.rs \u{b7} 1 passed \u{b7} 2 announced, 1 finished [no result]",
    )?;
    ui.checkpoint("test-run-stopped")
}
