//! Build, run and test with named Cargo configurations, and the test results.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "cargo-configuration-and-test-results",
    proves: "Test Results lists each test with its output and place, which opens; reruns by menu and keyboard keep the tested package; a feature added to Release in the configurations dialog and chosen in the Run menu makes Test pass; a run configuration created, renamed, duplicated and deleted in the dialog passes arguments and a machine-local environment value to Run with Debug pinned; the Run menu and the toolbar selectors switch run and build configurations; Stop keeps finished results and names what is missing",
    run: NativeRun::Fresh(cargo_configuration_and_test_results),
    checkpoints: &[
        "configurations",
        "test-failed",
        "failure-opened",
        "failed-test-rerun",
        "configured",
        "run-menu-choices",
        "configured-tests-passed",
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

/// Element id of the field above the configurations dialog's items.
const CONFIGURATION_INPUT: &str = "view.projects.configurations.input";

/// Element id of the button that closes the configurations dialog.
const CONFIGURATIONS_CLOSE: &str = "dialog.projects.configurations.close";

/// Element id of the summary line of Test Results.
const TEST_RUN: &str = "view.projects.tests.node.run";

const TEST_ITEM: &str = "view.projects.tests.node.";

fn configuration_item(item: &str) -> String {
    format!("view.projects.configurations.node.{item}")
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

/// Selects configurations dialog item `item`, types `text` into the field
/// above the items, and waits until item `shown` reads `label`.
fn type_configuration(
    ui: &mut Ui<'_>,
    item: &str,
    text: &str,
    (shown, label): (&str, &str),
) -> Outcome {
    submit_configuration(ui, item, text)?;
    expect_label(ui, &configuration_item(shown), label)
}

/// Submits an edit through the dialog without waiting for it to be saved.
fn submit_configuration(ui: &mut Ui<'_>, item: &str, text: &str) -> Outcome {
    ui.click(&configuration_item(item))?;
    ui.expect_selected(&configuration_item(item), true)?;
    ui.click(CONFIGURATION_INPUT)?;
    ui.expect_focused(CONFIGURATION_INPUT)?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.press("enter")
}

/// Selects dialog item `other` and waits until the field above the items is
/// empty and no element shows `value`, a machine-local value just entered.
fn expect_value_hidden(ui: &mut Ui<'_>, other: &str, value: &str) -> Outcome {
    ui.click(&configuration_item(other))?;
    ui.expect_selected(&configuration_item(other), true)?;
    ui.expect_text(CONFIGURATION_INPUT, "")?;
    ui.wait_for(&format!("no element showing {value:?}"), |snapshot| {
        !(snapshot.nodes.iter()).any(|node| {
            node.label.contains(value)
                || node
                    .value
                    .as_deref()
                    .is_some_and(|text| text.contains(value))
        })
    })
    .map(drop)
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
    expect_label(
        ui,
        TEST_RUN,
        "Test checks: failed (exit code 101); 1 passed, 1 failed, 0 ignored",
    )?;
    test_item(ui, "passed  tests::answer_is_positive")?;
    let failed = test_item(
        ui,
        "FAILED  tests::answer_is_forty_two  checks/src/lib.rs:14:9",
    )?;
    test_item(ui, "assertion `left == right` failed")?;
    ui.checkpoint("test-failed")?;

    // The failure's place opens in the editor.
    ui.double_click(&format!("{failed}:location"))?;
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
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: failed (exit code 101); 0 passed, 1 failed",
    )?;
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
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: failed (exit code 101); 0 passed, 1 failed",
    )?;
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
    expect_label(ui, &configuration_item("b/Debug"), "Debug (active)")?;
    ui.click(&configuration_item("b/Release"))?;
    ui.click(&configuration_item("b/Release/set/features"))?;
    ui.double_click(&configuration_item("b/Release/set/features/0"))?;
    expect_label(
        ui,
        &configuration_item("b/Release/set/features/0"),
        "[x] checks/fixed",
    )?;
    expect_label(
        ui,
        &configuration_item("b/Release/set/features"),
        "Features: checks/fixed  [shared]",
    )?;
    ui.checkpoint("configured")?;
    ui.click(&configuration_item("b/Release/set/features"))?;
    ui.click(&configuration_item("b/Release"))?;
    ui.expect_absent(&configuration_item("b/Release/set/features"))?;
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
    expect_label(
        ui,
        TEST_RUN,
        "Test checks: succeeded; 2 passed, 0 failed, 0 ignored",
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.build-configuration"),
            ("configuration.selected", "Build configuration: Release"),
            ("ui.activate", "toolbar.projects.test"),
            (
                "task.started",
                "cargo test -p checks --release --features=checks/fixed --message-format=json-diagnostic-rendered-ansi --color=always",
            ),
        ],
    )?;
    ui.checkpoint("configured-tests-passed")?;

    // Rerun Tests by keyboard runs only the selected test.
    let passed = test_item(ui, "passed  tests::answer_is_positive")?;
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
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: succeeded; 1 passed, 0 failed, 0 ignored",
    )?;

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
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: succeeded; 1 passed, 0 failed, 0 ignored",
    )?;

    // A run configuration of the selected target passes program arguments
    // and an environment value of this machine, with Debug pinned.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("target:slow:bin:slow"))?;
    ui.expect_selected(&project_node("target:slow:bin:slow"), true)?;
    ui.click("menu.run")?;
    ui.click("menu.run.edit-configurations")?;
    ui.double_click(&configuration_item("r-new"))?;
    expect_label(ui, &configuration_item("r/slow"), "slow")?;
    ui.click(&configuration_item("r/slow"))?;
    let mark = ui.trace_mark()?;
    submit_configuration(ui, "r/slow/arguments", "--greeting \"two words\"")?;
    let environment = configuration_item("r/slow/local-env");
    ui.click(&environment)?;
    ui.expect_selected(&environment, true)?;
    ui.click(CONFIGURATION_INPUT)?;
    ui.press("end")?;
    ui.expect_trace(mark, &[("ui.key_down", "enter"), ("ui.key_down", "end")])?;
    ui.checkpoint("argument-input")?;
    expect_label(
        ui,
        &configuration_item("r/slow/arguments"),
        "Arguments: --greeting 'two words'  [shared]",
    )?;
    type_configuration(
        ui,
        "r/slow/local-env",
        "SLOW_GREETING=hello",
        (
            "r/slow/local-env",
            "Environment on this machine: SLOW_GREETING (values hidden)  [this machine]",
        ),
    )?;
    expect_value_hidden(ui, "r/slow/arguments", "SLOW_GREETING=hello")?;
    ui.click(&configuration_item("r/slow/build"))?;
    ui.double_click(&configuration_item("r/slow/build/0"))?;
    expect_label(
        ui,
        &configuration_item("r/slow/build"),
        "Build configuration: Debug  [shared]",
    )?;
    ui.click(&configuration_item("r/slow/build"))?;
    ui.double_click(&configuration_item("r/slow/use"))?;
    expect_label(ui, &configuration_item("r/slow"), "slow (active)")?;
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
            "cargo run -p slow --bin slow --profile=dev --message-format=json-diagnostic-rendered-ansi --color=always -- --greeting 'two words'",
            "arguments: --greeting | two words",
            "greeting: hello",
        ],
    )?;
    ui.checkpoint("arguments-reached-program")?;

    // The dialog renames, duplicates and deletes run configurations.
    ui.press("alt-shift-f10")?;
    type_configuration(
        ui,
        "r/slow/name",
        "Slow greeting",
        ("r/Slow greeting", "Slow greeting (active)"),
    )?;
    ui.click(&configuration_item("r/Slow greeting"))?;
    ui.double_click(&configuration_item("r/Slow greeting/duplicate"))?;
    expect_label(
        ui,
        &configuration_item("r/Slow greeting copy"),
        "Slow greeting copy",
    )?;
    ui.click(&configuration_item("r/Slow greeting"))?;
    ui.click(&configuration_item("r/Slow greeting copy"))?;
    ui.double_click(&configuration_item("r/Slow greeting copy/delete"))?;
    ui.expect_absent(&configuration_item("r/Slow greeting copy"))?;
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
    test_item(ui, "passed  finishes_quickly")?;
    ui.click("toolbar.projects.stop")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test slow: stopped; 1 passed, 0 failed, 0 ignored",
    )?;
    test_item(
        ui,
        "tests/waits.rs (waits): 1 passed, 0 failed, 0 ignored (2 announced, 1 finished)",
    )?;
    ui.checkpoint("test-run-stopped")
}
