//! A Rust change in one workspace, from import to a committed repair.

use super::*;

/// Source created, tested and restored by the native workflow.
pub const EVERYDAY_MODULE: &str = "fixtures/workspace/app/src/workflow.rs";
use EVERYDAY_MODULE as MODULE;
const DEFINITION: &str = "fixtures/workspace/greeter/src/expectation.rs";
const MAIN: &str = "fixtures/workspace/app/src/main.rs";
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
    import_workspace(ui)?;
    find_and_navigate(ui)?;
    create_module(ui)?;
    complete_type(ui)?;
    extract_assertion(ui)?;
    preview_everyday_rename(ui)?;
    ui.checkpoint("rename-preview")?;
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

/// Opens the same two-file rename preview with the pre-edit fixture state.
pub fn prepare_everyday_rename(ui: &mut Ui<'_>) -> Outcome {
    let main = ui.read_file(MAIN)?;
    ui.change_file(MAIN, FileChange::Write(&format!("mod workflow;\n{main}")))?;
    ui.change_file(MODULE, FileChange::Write(&extracted_source()))?;
    import_workspace(ui)?;
    find_workspace_file(ui, "app/src/workflow.rs", "rename-module-found")?;
    wait_for_analysis(ui)?;
    preview_everyday_rename(ui)
}

fn import_workspace(ui: &mut Ui<'_>) -> Outcome {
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
    ui.expect_present(&project_node("target:greeter:lib:greeter"))
}

fn find_workspace_file(ui: &mut Ui<'_>, path: &str, checkpoint: &str) -> Outcome {
    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, path, 1)?;
    ui.expect_text_contains("doc.row.0", path)?;
    ui.checkpoint(checkpoint)?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_trace(mark, &[("ui.key_down", "enter"), ("document.opened", path)])
}

fn find_and_navigate(ui: &mut Ui<'_>) -> Outcome {
    find_workspace_file(ui, "app/src/main.rs", "main-found")?;
    let (tab, _) = selected_document(ui, "projects.source")?;
    ui.expect_text("doc.source", "fn main() {")?;
    ui.click("doc.source")?;
    go_to_position(ui, "2:30", "Ln 2, Col 30")?;
    let mark = ui.trace_mark()?;
    until_answered(ui, |ui| ui.press("f12"), in_greeter)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.f12"),
            ("command.executed", "language-server.definition"),
        ],
    )?;
    ui.checkpoint("dependency-definition")?;
    let (definition, _) = selected_document(ui, "projects.source")?;
    ui.click(&format!("{definition}.close"))?;
    ui.click(&format!("{tab}.close"))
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

fn wait_for_analysis(ui: &mut Ui<'_>) -> Outcome {
    ui.click(LANGUAGE_SERVERS_TAB)?;
    enlarge_bottom_dock(ui, 195.)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })
}

fn complete_type(ui: &mut Ui<'_>) -> Outcome {
    wait_for_analysis(ui)?;
    ui.click("doc.source")?;
    go_to_position(ui, "3:33", "Ln 3, Col 33")?;
    let matches = |line: &str| line.starts_with(TYPE) && line.contains("expectation");
    reveal_import_completion(ui, matches)?;
    let row = completion_row(ui, matches)?;
    ui.click(&row)?;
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
    expect_everyday_rename_unapplied(ui)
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
    const UNFORMATTED: &str = r#"assert_eq!( greeter::greeting("IDE"),expected.0 );"#;
    replace_assertion(ui, UNFORMATTED)?;
    ui.press("home")?;
    ui.type_text("// Check the library default.")?;
    ui.press("enter")?;
    let mark = ui.trace_mark()?;
    ui.press("alt-shift-f")?;
    ui.expect_trace(
        mark,
        &[("command.executed", "language-server.format-document")],
    )?;
    ui.expect_text("doc.source", &format!("    {ASSERTION}"))?;
    let failing = saved.replace(
        ASSERTION,
        &format!("// Check the library default.\n    {ASSERTION}"),
    );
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
    test_item(
        ui,
        "FAILED  workflow::edited_greeting  app/src/workflow.rs:11:5",
    )?;
    ui.checkpoint("edited-test-failed")?;

    ui.click(BUILD_OUTPUT_TAB)?;
    expect_stopped_output(
        ui,
        &[
            "app/src/workflow.rs:11:",
            r#"  left: "Hello, IDE!""#,
            r#" right: "Hello, IDE?""#,
        ],
    )?;
    ui.checkpoint("failure-from-edited-source")?;

    fix_expected_greeting(ui, &failing)?;
    let before = ORIGINAL_DEFINITION.replace(TYPE, RENAMED_TYPE);
    let repaired = before.replace("Hello, IDE?", "Hello, IDE!");
    let mark = ui.trace_mark()?;
    choose(ui, "run", "rerun-tests")?;
    ui.expect_trace(
        mark,
        &[
            ("command.executed", "projects.rerun-tests"),
            ("dialog.opened", "save-before-launch"),
        ],
    )?;
    ui.expect_text_contains(SAVE_LAUNCH_MESSAGE, "greeter/src/expectation.rs")?;
    ui.expect_file(DEFINITION, &before)?;
    ui.expect_no_trace(mark, "task.started")?;
    approve_source_save(ui, "greeter/src/expectation.rs", TEST_FILTER)?;
    ui.expect_file(MODULE, &failing)?;
    ui.expect_file(DEFINITION, &repaired)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test bin app · workflow::edited_greeting: succeeded; 1 passed",
    )?;
    test_item(ui, "passed  workflow::edited_greeting")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("repaired-test-passed")
}

fn fix_expected_greeting(ui: &mut Ui<'_>, module: &str) -> Outcome {
    ui.click("doc.source")?;
    expect_completion_source(ui, module)?;
    go_to_position(ui, "9:23", "Ln 9, Col 23")?;
    until_answered(
        ui,
        |ui| ui.press("f12"),
        |frame| {
            frame
                .with_prefix("doc.tab.projects.source:")
                .iter()
                .any(|tab| tab.selected && tab.id.ends_with("greeter/src/expectation.rs"))
        },
    )?;
    ui.click("doc.source")?;
    expect_document(ui, &ORIGINAL_DEFINITION.replace(TYPE, RENAMED_TYPE))?;
    go_to_position(ui, "6:9", "Ln 6, Col 9")?;
    ui.press("shift-end")?;
    ui.type_text(r#"Self("Hello, IDE!")"#)?;
    ui.expect_text("doc.source", r#"        Self("Hello, IDE!")"#)?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.checkpoint("diagnostic-repair")
}

/// Builds, tests the generated integration greeting and stops the app at a source breakpoint.
pub fn build_and_debug_everyday(ui: &mut Ui<'_>) -> Outcome {
    let main = open_everyday_main(ui)?;
    let target = project_node("target:app:bin:app");
    ui.expect_selected(&target, true)?;
    let mark = ui.trace_mark()?;
    ui.click("toolbar.projects.build")?;
    expect_task(ui, "Build bin app: succeeded")?;
    ui.expect_trace(mark, &[("task.started", "cargo build -p app --bin app")])?;
    ui.checkpoint("workspace-built")?;

    ui.click(&project_node("target:app:test:generated_greeting"))?;
    let mark = ui.trace_mark()?;
    choose(ui, "run", "test")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test test generated_greeting: succeeded; 1 passed",
    )?;
    ui.expect_trace(
        mark,
        &[(
            "task.started",
            "cargo test -p app --test generated_greeting",
        )],
    )?;
    test_item(ui, "passed  generated_greeting")?;
    ui.checkpoint("generated-integration-test-passed")?;

    ui.click(&target)?;
    ui.click(&main)?;
    ui.click("doc.gutter.3")?;
    ui.expect_text_contains("doc.gutter.3", "Unverified breakpoint")?;
    let mark = ui.trace_mark()?;
    choose(ui, "run", "debug")?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_trace(mark, &[("debug.location", "app/src/main.rs:3")])
    })?;
    ui.expect_text_contains("doc.gutter.3", "Verified breakpoint")?;
    ui.expect_text_contains("doc.gutter.3", "Current execution line")?;
    ui.checkpoint("workspace-breakpoint")?;
    ui.press("shift-f2")?;
    ui.expect_trace(mark, &[("debug.ended", "Debugging stopped")])?;
    ui.expect_file(
        MAIN,
        &format!(
            "mod workflow;\n{}",
            include_str!("../../../../fixtures/projects/workspace/app/src/main.rs")
        ),
    )
}

/// Opens the edited binary source without assuming its saved cursor position.
pub fn open_everyday_main(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.double_click(&project_node("target:app:bin:app"))?;
    let selected_main = |tab: &&retrowork_workbench::semantics::UiNode| {
        tab.selected && tab.id.starts_with("doc.tab.projects.source:") && tab.id.ends_with(MAIN)
    };
    let frame = ui.wait_for("the selected workspace main source", |frame| {
        frame.nodes.iter().any(|tab| selected_main(&tab))
    })?;
    Ok(frame
        .nodes
        .iter()
        .find(selected_main)
        .expect("selected main source")
        .id
        .clone())
}

/// Opens the renamed type from a project text search and leaves its source selected.
pub fn search_everyday(ui: &mut Ui<'_>) -> Outcome {
    open_project_text_search(ui)?;
    ui.type_text("pub struct ExpectedGreeting")?;
    ui.press("enter")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 1 match in 1 file")?;
    ui.expect_text_contains("doc.project-search.file.0", "greeter/src/expectation.rs")?;
    ui.checkpoint("workspace-text-search")?;
    ui.click("doc.project-search.match.1")?;
    ui.expect_text_contains("doc.source", "pub struct ExpectedGreeting")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 1")
}

/// Repairs an invalid manifest in the editor while retaining the open workspace.
pub fn recover_everyday_manifest(ui: &mut Ui<'_>) -> Outcome {
    let original = ui.read_file(REFRESH_MANIFEST)?;
    browse_files(ui, ".")?;
    ui.double_click(&file_node("Cargo.toml"))?;
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("!")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-s")?;
    ui.expect_trace(mark, &[("project.refresh_failed", "cargo metadata")])?;
    ui.click(PROJECTS_TAB)?;
    ui.expect_present(&project_node("target:app:bin:app"))?;
    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    let problem = health_entry(ui, "Reload", "cargo metadata")?;
    ui.expect_file(REFRESH_MANIFEST, &format!("!{original}"))?;
    ui.checkpoint("invalid-workspace-manifest")?;
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-s")?;
    ui.expect_trace(mark, &[("project.refreshed", "workspace")])?;
    ui.expect_absent(&problem)?;
    ui.expect_file(REFRESH_MANIFEST, &original)
}

/// Runs the visible recovery action for a failed workspace server.
pub fn everyday_analyzer_issue(ui: &mut Ui<'_>, reason: &str, checkpoint: &str) -> Outcome<String> {
    reach_dock_tab(ui, "bottom", HEALTH_TAB)?;
    let issue = health_entry(ui, "Language Server (rust-analyzer)", reason)?;
    ui.checkpoint(checkpoint)?;
    Ok(issue)
}

/// Restarts the failed server and waits for a usable workspace.
pub fn recover_everyday_analyzer(ui: &mut Ui<'_>, issue: &str, ready: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.double_click(&format!("{issue}/action"))?;
    ui.expect_trace(
        mark,
        &[("command.executed", "language-server.restart-server")],
    )?;
    expect_everyday_analyzer_ready(ui)?;
    ui.expect_absent(issue)?;
    ui.checkpoint(ready)
}

/// Waits for the workspace analysis status to become ready.
pub fn expect_everyday_analyzer_ready(ui: &mut Ui<'_>) -> Outcome {
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text(ANALYSIS_STATUS, "workspace: Analysis ready")
    })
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
