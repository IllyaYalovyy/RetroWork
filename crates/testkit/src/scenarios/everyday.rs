//! A Rust change that stays in the same workspace from import to test rerun.

use super::*;

const MODULE: &str = "fixtures/workspace/app/src/workflow.rs";
const DEFINITION: &str = "fixtures/workspace/greeter/src/expectation.rs";
const ORIGINAL_DEFINITION: &str =
    include_str!("../../../../fixtures/projects/workspace/greeter/src/expectation.rs");
const TYPE: &str = "GreetingExpectation";
const RENAMED_TYPE: &str = "ExpectedGreeting";
const IMPORT: &str = "use greeter::expectation::GreetingExpectation;";
const DECLARATION: &str = "let expected: GreetingExpect = Default::default();";
const COMPLETED_DECLARATION: &str = "let expected: GreetingExpectation = Default::default();";
const ASSERTION: &str = r#"assert_eq!(greeter::greeting("IDE"), expected.0);"#;
const TEST_FILTER: &str = "-- workflow::edited_greeting --exact";

pub(super) fn everyday_rust(ui: &mut Ui<'_>) -> Outcome {
    prepare_everyday_rename(ui)?;
    apply_everyday_rename(ui)?;
    let original = extracted_source();
    let renamed = original.replace(TYPE, RENAMED_TYPE);
    let renamed_definition = ORIGINAL_DEFINITION.replace(TYPE, RENAMED_TYPE);
    expect_completion_source(ui, &renamed)?;
    ui.expect_file(MODULE, &original)?;
    ui.expect_file(DEFINITION, &renamed_definition)?;
    ui.checkpoint("rename-applied")?;

    let mark = ui.trace_mark()?;
    choose(ui, "code", "undo-edit")?;
    ui.expect_trace(mark, &[("command.executed", "language-server.undo-edit")])?;
    ui.expect_text("status.message", "Undid the language edit in 2 files")?;
    expect_completion_source(ui, &original)?;
    ui.expect_file(MODULE, &original)?;
    ui.expect_file(DEFINITION, ORIGINAL_DEFINITION)?;
    ui.checkpoint("rename-undone")?;

    preview_everyday_rename(ui)?;
    apply_everyday_rename(ui)?;
    ui.click("doc.source")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(MODULE, &renamed)?;
    ui.expect_file(DEFINITION, &renamed_definition)?;
    test_new_module(ui, &renamed)
}

/// Imports the workspace and stages the completed, extracted module for rename.
pub fn prepare_everyday_rename(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    choose(ui, "file", "import-project")?;
    ui.choose_folder(Some("fixtures/workspace"))?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text("status.message", "Opened workspace (4 units, Cargo)")
    })?;
    ui.expect_trace(
        mark,
        &[
            ("command.executed", "projects.import"),
            ("project.opened", "workspace"),
        ],
    )?;
    ui.expect_present(&project_node("target:greeter:lib:greeter"))?;
    create_module(ui)?;
    complete_type(ui)?;
    extract_assertion(ui)?;
    preview_everyday_rename(ui)
}

fn create_module(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    choose(ui, "file", "new-file")?;
    ui.choose_save_path(Some(MODULE))?;
    ui.expect_trace(mark, &[("file.created", MODULE)])?;
    ui.expect_file(MODULE, "")?;
    let (module_tab, _) = selected_document(ui, "projects.source")?;
    ui.click(&format!("{module_tab}.close"))?;
    ui.expect_absent(&module_tab)?;

    let main = select_workspace_main(ui)?;
    let original = ui.read_file(&main)?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("mod workflow;")?;
    ui.press("enter")?;
    ui.press("ctrl-s")?;
    ui.expect_file(&main, &format!("mod workflow;\n{original}"))?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.click(&format!("doc.tab.projects.source:{main}.close"))?;

    choose(ui, "file", "open-file")?;
    ui.choose_file(Some(MODULE))?;
    ui.expect_selected(&module_tab, true)?;
    ui.expect_text("doc.source", "")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("module-opened")?;
    ui.click("doc.source")?;
    ui.type_text("#[test]")?;
    ui.press("enter")?;
    ui.type_text("fn edited_greeting() {")?;
    ui.press("enter")?;
    ui.type_text(DECLARATION)?;
    ui.press("enter")?;
    ui.type_text(ASSERTION)?;
    ui.press("ctrl-end")?;
    ui.press("enter")?;
    ui.expect_text("doc.save-state", "Modified")
}

fn complete_type(ui: &mut Ui<'_>) -> Outcome {
    ui.click(LANGUAGE_SERVERS_TAB)?;
    enlarge_bottom_dock(ui, 195.)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    ui.click("doc.source")?;
    go_to_position(ui, "3:33", "Ln 3, Col 33")?;
    let matches = |line: &str| line.starts_with(TYPE) && line.contains("expectation");
    reveal_import_completion(ui, matches)?;
    let row = assistance_row(ui, matches)?;
    ui.double_click(&row)?;
    ui.expect_text_contains("status.message", "Applied `GreetingExpectation")?;
    let expected = format!(
        "{IMPORT}\n\n#[test]\nfn edited_greeting() {{\n    {COMPLETED_DECLARATION}\n    {ASSERTION}\n}}\n"
    );
    expect_completion_source(ui, &expected)?;
    ui.checkpoint("import-completed")
}

fn extracted_source() -> String {
    format!(
        "{IMPORT}\n\n#[test]\nfn edited_greeting() {{\n    fun_name();\n}}\n\nfn fun_name() {{\n    {COMPLETED_DECLARATION}\n    {ASSERTION}\n}}\n"
    )
}

fn extract_assertion(ui: &mut Ui<'_>) -> Outcome {
    go_to_position(ui, "5:5", "Ln 5, Col 5")?;
    ui.press("shift-down")?;
    ui.press("shift-end")?;
    ui.expect_text(
        "doc.selection",
        &format!("{COMPLETED_DECLARATION}\n    {ASSERTION}"),
    )?;
    request_rust_extraction(ui)?;
    let row = assistance_row(ui, is_extract_function)?;
    ui.double_click(&row)?;
    ui.expect_text_contains("status.message", "Applied `Extract into")?;
    let extracted = extracted_source();
    expect_completion_source(ui, &extracted)?;
    ui.checkpoint("assertion-extracted")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(MODULE, &extracted)
}

fn preview_everyday_rename(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.source")?;
    // Renaming at the import would create a local alias.
    go_to_position(ui, "9:23", "Ln 9, Col 23")?;
    request_rename(ui, true, RENAMED_TYPE)?;
    expect_preview_files(ui, &["app/src/workflow.rs", "greeter/src/expectation.rs"])?;
    expect_everyday_rename_unapplied(ui)?;
    ui.checkpoint("rename-preview")
}

/// Ensures the rename is still pending and both files retain their contents.
pub fn expect_everyday_rename_unapplied(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_present(EDIT_APPLY)?;
    ui.expect_text("doc.source", &format!("    {COMPLETED_DECLARATION}"))?;
    let tabs = source_tabs(ui)?;
    if tabs.len() != 1 || !tabs[0].ends_with("app/src/workflow.rs") {
        return Err(format!(
            "expected only workflow.rs open for rename, found {tabs:?}"
        ));
    }
    ui.expect_file(MODULE, &extracted_source())?;
    ui.expect_file(DEFINITION, ORIGINAL_DEFINITION)
}

/// Applies the two-file rename only if the click reaches the preview control.
pub fn apply_everyday_rename(ui: &mut Ui<'_>) -> Outcome {
    apply_rename_preview(ui, "Renamed `GreetingExpectation` in 2 files")
}

fn test_new_module(ui: &mut Ui<'_>, saved: &str) -> Outcome {
    const UNFORMATTED: &str = r#"assert_eq!(greeter::greeting("IDE?"),expected.0);"#;
    const FAILING: &str = r#"assert_eq!(greeter::greeting("IDE?"), expected.0);"#;
    replace_assertion(ui, UNFORMATTED)?;
    let mark = ui.trace_mark()?;
    ui.press("alt-shift-f")?;
    ui.expect_trace(
        mark,
        &[("command.executed", "language-server.format-document")],
    )?;
    ui.expect_text("doc.source", &format!("    {FAILING}"))?;
    let failing = saved.replace(ASSERTION, FAILING);
    expect_completion_source(ui, &failing)?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_file(MODULE, saved)?;
    ui.checkpoint("formatted-dirty-module")?;

    go_to_position(ui, "4:8", "Ln 4, Col 8")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    wait_for_cursor_menu(ui, TEST_CURSOR, None)?;
    ui.click(TEST_CURSOR)?;
    expect_test_save_question(ui, mark, "rust.test-at-cursor", saved)?;
    ui.checkpoint("test-save-question")?;
    approve_source_save(ui, "app/src/workflow.rs", TEST_FILTER)?;
    ui.expect_file(MODULE, &failing)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test bin app · workflow::edited_greeting: failed (exit code 101); 0 passed, 1 failed",
    )?;
    test_item(ui, "FAILED  workflow::edited_greeting")?;
    ui.checkpoint("edited-test-failed")?;

    ui.click(BUILD_OUTPUT_TAB)?;
    expect_stopped_output(
        ui,
        &[
            "app/src/workflow.rs:10:",
            r#"  left: "Hello, IDE?!""#,
            r#" right: "Hello, IDE!""#,
        ],
    )?;
    ui.checkpoint("failure-from-edited-source")?;

    replace_assertion(ui, ASSERTION)?;
    expect_completion_source(ui, saved)?;
    let mark = ui.trace_mark()?;
    choose(ui, "run", "rerun-tests")?;
    expect_test_save_question(ui, mark, "projects.rerun-tests", &failing)?;
    approve_source_save(ui, "app/src/workflow.rs", TEST_FILTER)?;
    ui.expect_file(MODULE, saved)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test bin app · workflow::edited_greeting: succeeded; 1 passed",
    )?;
    test_item(ui, "passed  workflow::edited_greeting")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("repaired-test-passed")
}

fn replace_assertion(ui: &mut Ui<'_>, assertion: &str) -> Outcome {
    ui.click("doc.source")?;
    go_to_position(ui, "10:5", "Ln 10, Col 5")?;
    ui.press("shift-end")?;
    ui.type_text(assertion)?;
    ui.expect_text("doc.source", &format!("    {assertion}"))?;
    ui.expect_text("doc.save-state", "Modified")
}

fn expect_test_save_question(ui: &mut Ui<'_>, mark: u64, command: &str, saved: &str) -> Outcome {
    ui.expect_trace(
        mark,
        &[
            ("command.executed", command),
            ("dialog.opened", "save-before-launch"),
        ],
    )?;
    ui.expect_text_contains(SAVE_LAUNCH_MESSAGE, "app/src/workflow.rs")?;
    ui.expect_file(MODULE, saved)?;
    ui.expect_no_trace(mark, "task.started")
}
