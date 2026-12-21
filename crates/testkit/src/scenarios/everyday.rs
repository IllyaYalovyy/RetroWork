//! A Rust change in one workspace, from opening the checkout to a committed repair.

use super::*;

/// Source created, tested and restored by the native workflow.
pub const EVERYDAY_MODULE: &str = "fixtures/workspace/app/src/workflow.rs";
use EVERYDAY_MODULE as MODULE;
const DEFINITION: &str = "fixtures/workspace/greeter/src/expectation.rs";
const MAIN: &str = "fixtures/workspace/app/src/main.rs";
const ORIGINAL_MAIN: &str = include_str!("../../../../fixtures/projects/workspace/app/src/main.rs");
const ORIGINAL_DEFINITION: &str =
    include_str!("../../../../fixtures/projects/workspace/greeter/src/expectation.rs");
const TYPE: &str = "GreetingExpectation";
const RENAMED_TYPE: &str = "ExpectedGreeting";
const IMPORT: &str = "use greeter::expectation::GreetingExpectation;";
const PREFIX: &str = "GreetingExpect";
const COMPLETED_DECLARATION: &str = "let expected: GreetingExpectation = Default::default();";
const ASSERTION: &str = r#"assert_eq!(greeter::greeting("IDE"), expected.0);"#;
const TEST_FILTER: &str = "-- workflow::edited_greeting --exact";
const CARGO_STATUS: &str = "status.cargo";
const BUILD_COMMAND: &str = "cargo build -p app --bin app";
const CHECK_COMMAND: &str = "cargo check -p app --bin app";
const CHECK_ITEM: &str = "menu.run.cargo.check";

pub(super) fn everyday_rust(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_selected(PROJECTS_TAB, true)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_present("doc.empty")?;
    ui.expect_absent(&project_node("project"))?;
    ui.expect_trace_count(0, "module.activated", "sample.", 0)?;
    ui.expect_trace_count(0, "module.activated", "retrowork.log", 0)?;
    ui.expect_no_trace(0, "layout.changed")?;
    ui.checkpoint("ordinary-startup")?;

    open_workspace(ui)?;
    let main = navigate_from_projects(ui)?;
    inspect_build_error(ui, &main)?;
    retry_failed_check(ui)?;
    ui.click(&format!("{main}.close"))?;
    create_module(ui)?;
    complete_type(ui)?;
    extract_assertion(ui)?;
    preview_everyday_rename(ui)?;
    ui.checkpoint("rename-preview")?;
    apply_everyday_rename(ui)?;
    let original = extracted_source();
    let renamed = original.replace(TYPE, RENAMED_TYPE);
    let renamed_definition = ORIGINAL_DEFINITION.replace(TYPE, RENAMED_TYPE);
    ui.checkpoint("rename-applied")?;

    let mark = ui.trace_mark()?;
    choose(ui, "code", "undo-edit")?;
    ui.expect_trace(mark, &[("command.executed", "language-server.undo-edit")])?;
    expect_source(ui, &original)?;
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
    open_workspace(ui)?;
    find_workspace_file(ui, "app/src/workflow.rs", "rename-module-found")?;
    expect_everyday_analyzer_ready(ui)?;
    preview_everyday_rename(ui)
}

fn open_workspace(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    request_open_folder(ui)?;
    type_project(ui, "workspace", "app")?;
    ui.expect_trace(
        mark,
        &[
            ("command.executed", "projects.open"),
            ("dialog.opened", "folder"),
            ("project.opened", "workspace"),
        ],
    )?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    expect_label(ui, &project_node("project"), "workspace (Cargo)")?;
    ui.expect_present(&project_node("unit:greeter"))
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

fn navigate_from_projects(ui: &mut Ui<'_>) -> Outcome<String> {
    let mark = ui.trace_mark()?;
    dismiss_details(ui)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-j"),
            ("layout.changed", "bottom 190 hidden"),
            ("command.executed", "view.toggle-bottom-dock"),
        ],
    )?;
    let target = project_node("target:app:bin:app");
    ui.visible(&project_node("unit:greeter"))?;
    let mark = ui.trace_mark()?;
    let tab = open_everyday_main(ui)?;
    ui.expect_trace(mark, &[("document.opened", MAIN)])?;
    ui.expect_selected(&target, true)?;
    ui.expect_focused("doc.source")?;
    expect_document(ui, ORIGINAL_MAIN)?;
    expect_everyday_analyzer_ready(ui)?;
    ui.visible(ANALYSIS_STATUS)?;
    ui.visible(CARGO_STATUS)?;
    ui.expect_text(CARGO_STATUS, "Cargo: Unchecked")?;
    ui.expect_absent("dock.bottom")?;
    ui.checkpoint("default-projects")?;

    go_to_position(ui, "2:30", "Ln 2, Col 30")?;
    let mark = ui.trace_mark()?;
    until_answered(ui, |ui| ui.press("f12"), in_greeter)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.f12"),
            ("command.executed", "language-server.definition"),
            ("document.opened", GREETER_LIB),
        ],
    )?;
    ui.expect_focused("doc.source")?;
    ui.expect_text("doc.source", "pub fn greeting(name: &str) -> String {")?;
    ui.checkpoint("dependency-definition")?;
    let (definition, _) = selected_document(ui, "projects.source")?;
    let mark = ui.trace_mark()?;
    ui.press("alt-left")?;
    ui.expect_trace(mark, &[("command.executed", "editor.back")])?;
    ui.expect_selected(&tab, true)?;
    ui.expect_focused("doc.source")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 30 ")?;
    ui.checkpoint("back-to-app")?;
    ui.click(&format!("{definition}.close"))?;
    Ok(tab)
}

fn inspect_build_error(ui: &mut Ui<'_>, main_tab: &str) -> Outcome {
    const BROKEN_LINE: &str = r#"    println!("{}", greeter::greeting(17));"#;
    let original_line = ORIGINAL_MAIN.lines().nth(1).expect("greeting call");
    let broken = ORIGINAL_MAIN.replace(original_line, BROKEN_LINE);
    edit_greeting_line(ui, BROKEN_LINE)?;
    ui.expect_file(MAIN, &broken)?;
    let mark = ui.trace_mark()?;
    ui.click("toolbar.projects.build")?;
    expect_task(ui, "Build bin app: failed (exit code 101)")?;
    ui.expect_trace(mark, &[("task.started", BUILD_COMMAND)])?;
    enlarge_bottom_dock(ui, 155.)?;
    expect_build_line(ui, "app/src/main.rs:2:38")?;
    expect_build_line(ui, "----------------- ^^ expected `&str`")?;
    ui.checkpoint("compiler-error-range")?;
    dismiss_details(ui)?;
    ui.expect_text(CARGO_STATUS, "Cargo: Build source errors")?;
    ui.visible(CARGO_STATUS)?;
    ui.checkpoint("build-source-errors")?;

    let mark = ui.trace_mark()?;
    ui.click(CARGO_STATUS)?;
    ui.expect_trace(mark, &[("command.executed", "projects.show-cargo-status")])?;
    ui.expect_selected(PROBLEMS_TAB, true)?;
    let problem = "view.projects.problems.row.0";
    ui.expect_text(
        problem,
        "error\tmismatched types\tapp/src/main.rs:2:38\tCargo",
    )?;
    ui.click(problem)?;
    ui.expect_selected(main_tab, true)?;
    ui.expect_text("doc.source", BROKEN_LINE)?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 38 ")?;
    ui.checkpoint("diagnostic-inspected")?;
    dismiss_details(ui)?;
    ui.expect_text(CARGO_STATUS, "Cargo: Build source errors")?;
    ui.checkpoint("diagnostic-dismissed")?;
    edit_greeting_line(ui, original_line)?;
    ui.expect_file(MAIN, ORIGINAL_MAIN)
}

fn retry_failed_check(ui: &mut Ui<'_>) -> Outcome {
    const CARGO_CONFIG: &str = ".cargo/config.toml";
    const MISSING_WRAPPER: &str = "missing-workflow-compiler-wrapper";
    // This config sits above the checkout so Cargo reads it without changing the project.
    ui.change_file(
        CARGO_CONFIG,
        FileChange::Write(&format!(
            "[build]\nrustc-wrapper = \"./{MISSING_WRAPPER}\"\n"
        )),
    )?;
    let failure = (|| {
        // Status bar items shift whenever a label to their left changes width,
        // so a status bar click can land on a neighbour. The menu does not move.
        ui.click("menu.run")?;
        let mark = ui.trace_mark()?;
        ui.click(CHECK_ITEM)?;
        expect_task(ui, "Check bin app: failed (exit code 101)")?;
        ui.expect_trace(
            mark,
            &[
                ("ui.activate", CHECK_ITEM),
                ("task.started", CHECK_COMMAND),
                ("task.finished", "Check bin app: failed"),
            ],
        )?;
        expect_build_line(ui, "could not execute process")?;
        expect_build_line(ui, MISSING_WRAPPER)?;
        ui.checkpoint("tool-failure-output")?;
        ui.click(PROBLEMS_TAB)?;
        ui.expect_selected(PROBLEMS_TAB, true)?;
        ui.wait_for("Problems contains no Cargo diagnostics", |frame| {
            frame
                .with_prefix("view.projects.problems.row.")
                .iter()
                .all(|row| {
                    row.value
                        .as_deref()
                        .is_some_and(|cells| !cells.ends_with("\tCargo"))
                })
        })?;
        ui.checkpoint("tool-failure-problems")?;
        dismiss_details(ui)?;
        ui.expect_text(CARGO_STATUS, "Cargo: Check failed")?;
        ui.visible(CARGO_STATUS)?;
        ui.checkpoint("cargo-tool-failed")
    })();
    ui.change_file(CARGO_CONFIG, FileChange::Remove)?;
    failure?;

    ui.click(CARGO_STATUS)?;
    ui.expect_selected(HEALTH_TAB, true)?;
    let issue = health_entry(ui, "cargo check", "could not execute process")?;
    let retry = format!("{issue}/action");
    expect_label(ui, &retry, "↻ Retry Check")?;
    ui.checkpoint("cargo-retry-offered")?;
    let mark = ui.trace_mark()?;
    ui.double_click(&retry)?;
    ui.expect_trace(mark, &[("task.started", CHECK_COMMAND)])?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text(CARGO_STATUS, "Cargo: Check passed")?;
        ui.expect_tooltip(CARGO_STATUS, "Check passed · app · bin app · Debug")
    })?;
    dismiss_details(ui)?;
    ui.visible(CARGO_STATUS)?;
    ui.click("doc.source")?;
    expect_active_source(ui, MAIN)?;
    expect_document(ui, ORIGINAL_MAIN)?;
    ui.checkpoint("cargo-retried")
}

fn dismiss_details(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-j")?;
    ui.expect_absent("dock.bottom")
}

fn edit_greeting_line(ui: &mut Ui<'_>, line: &str) -> Outcome {
    ui.click("doc.source")?;
    go_to_position(ui, "2:1", "Ln 2, Col 1 ")?;
    ui.press("shift-end")?;
    ui.type_text(line)?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")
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
    ui.type_text(&format!("let expected: {PREFIX};"))?;
    ui.press("left")?;
    ui.expect_text("doc.save-state", "Modified")
}

fn complete_type(ui: &mut Ui<'_>) -> Outcome {
    expect_everyday_analyzer_ready(ui)?;
    expect_active_source(ui, MODULE)?;
    ui.expect_text("doc.source", &format!("    let expected: {PREFIX};"))?;
    let matches = |line: &str| line.starts_with(TYPE) && line.contains("expectation");
    reveal_import_completion(ui, matches)?;
    let row = source_choice_row(ui, matches)?;
    ui.wait_for("completion rows filtered by GreetingExpect", |frame| {
        frame.find(&row).is_some()
            && frame
                .with_prefix(COMPLETION_ROW)
                .iter()
                .all(|item| item.label.starts_with(PREFIX))
    })?;
    ui.checkpoint("completion-filtered")?;
    let mark = ui.trace_mark()?;
    ui.click(&row)?;
    ui.expect_trace(mark, &[("ui.activate", &row)])?;
    ui.expect_absent(SOURCE_CHOICES)?;
    expect_active_source(ui, MODULE)?;
    ui.expect_text("doc.source", &format!("    let expected: {TYPE};"))?;
    ui.type_text(" = Default::default()")?;
    ui.press("end")?;
    ui.press("enter")?;
    ui.type_text(ASSERTION)?;
    ui.press("ctrl-end")?;
    ui.press("enter")?;
    let expected = format!(
        "{IMPORT}\n\n#[test]\nfn edited_greeting() {{\n    {COMPLETED_DECLARATION}\n    {ASSERTION}\n}}\n"
    );
    expect_source(ui, &expected)?;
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
    pick_source_choice(ui, is_extract_function)?;
    ui.expect_present(EDIT_APPLY)?;
    ui.click(EDIT_APPLY)?;
    ui.expect_absent(EDIT_APPLY)?;
    expect_active_source(ui, MODULE)?;
    let extracted = extracted_source();
    expect_source(ui, &extracted)?;
    ui.checkpoint("assertion-extracted")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(MODULE, &extracted)
}

fn preview_everyday_rename(ui: &mut Ui<'_>) -> Outcome {
    const CALLER: &str = "app/src/workflow.rs";
    const DECLARATION: &str = "greeter/src/expectation.rs";
    ui.click("doc.source")?;
    // Renaming at the import would create a local alias.
    go_to_position(ui, "9:23", "Ln 9, Col 23")?;
    request_rename(ui, true, RENAMED_TYPE)?;
    expect_preview_files(ui, &[CALLER])?;
    // The diff only draws visible headers. Fold the caller's hunks to expose the declaration.
    set_preview_disclosure(ui, CALLER, true)?;
    expect_preview_files(ui, &[CALLER, DECLARATION])?;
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
    let mark = ui.trace_mark()?;
    ui.click(EDIT_APPLY)?;
    ui.expect_trace(mark, &[("ui.activate", EDIT_APPLY)])?;
    ui.expect_absent(EDIT_APPLY)?;
    expect_active_source(ui, MODULE)?;
    let original = extracted_source();
    expect_source(ui, &original.replace(TYPE, RENAMED_TYPE))?;
    ui.expect_file(MODULE, &original)?;
    ui.expect_file(DEFINITION, &ORIGINAL_DEFINITION.replace(TYPE, RENAMED_TYPE))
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
    expect_source(ui, &failing)?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_file(MODULE, saved)?;
    ui.checkpoint("formatted-dirty-module")?;

    go_to_position(ui, "4:8", "Ln 4, Col 8")?;
    expect_active_source(ui, MODULE)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    wait_for_cursor_menu(ui, TEST_CURSOR, None)?;
    ui.click(TEST_CURSOR)?;
    expect_test_save_question(ui, mark, "rust.test-at-cursor", saved)?;
    ui.checkpoint("test-save-question")?;
    approve_source_save(ui, "app/src/workflow.rs", TEST_FILTER)?;
    ui.expect_trace_count(mark, "task.started", "cargo test -p app --bin app", 1)?;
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
    ui.expect_trace_count(mark, "task.started", "cargo test -p app --bin app", 1)?;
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
    expect_source(ui, module)?;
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
    ui.expect_file(MAIN, &format!("mod workflow;\n{}", ORIGINAL_MAIN))
}

/// Opens the edited binary source without assuming its saved cursor position.
pub fn open_everyday_main(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.click(PROJECTS_TAB)?;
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
    expect_active_source(ui, DEFINITION)?;
    ui.expect_text(
        "doc.source",
        "pub struct ExpectedGreeting(pub &'static str);",
    )?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 1 ")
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
        ui.expect_text(ANALYSIS_STATUS, "Analysis ready")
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
