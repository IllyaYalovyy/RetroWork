//! rust-analyzer's problems, definitions, references and symbols in the editor, Problems and Navigation.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "rust-analyzer-diagnostics-and-navigation",
    proves: "rust-analyzer errors are underlined and listed in Problems, and definitions, references and symbols open the right file and place by keyboard, menu and pointer; Alt+Left and Alt+Right return from a definition and a listed result; outdated results are refused; Navigation and Problems chosen for the right dock by keyboard show each location and message and open it",
    run: NativeRun::Fresh(rust_analyzer_diagnostics_and_navigation),
    checkpoints: &[
        "diagnostic-underlined",
        "problem-listed",
        "problem-opened",
        "definition-opened",
        "unsaved-reference-opened",
        "references-listed",
        "outdated-result-refused",
        "symbol-opened",
        "navigation-on-the-right",
        "problems-on-the-right",
        "final",
    ],
};

fn rust_analyzer_diagnostics_and_navigation(ui: &mut Ui<'_>) -> Outcome {
    let main = open_workspace_main(ui)?;
    diagnose_and_navigate_rust(ui, &main)
}

/// With the workspace fixture's `app/src/main.rs` open as `main`, waits until
/// rust-analyzer is ready, then:
///
/// - types a module without a file, sees rust-analyzer's error underlined
///   in the editor and listed in Problems, and selects it to move the cursor
///   back to it;
/// - goes to the definition of `greeter::greeting` in the other package with
///   F12 and from the Go menu;
/// - lists references to the unsaved call from the Go menu in the greeter
///   package, and with Shift+F12 in `main.rs`, opening both;
/// - lists document symbols with Ctrl+Shift+O and from the Go menu and opens
///   one, and sees a symbol refused after its file was edited.
pub fn diagnose_and_navigate_rust(ui: &mut Ui<'_>, main: &str) -> Outcome {
    let main_tab = format!("doc.tab.projects.source:{main}");
    open_panel(ui, LANGUAGE_SERVERS)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;

    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("mod missing;")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 1")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text_contains("doc.diagnostics", "Error 1:1 unresolved module")
    })?;
    ui.checkpoint("diagnostic-underlined")?;
    ui.click(PROBLEMS_TAB)?;
    let problem = row_where(ui, PROBLEM_ROW, |cells| {
        cells.starts_with("error\tunresolved module")
            && cells.ends_with("app/src/main.rs:1:1\trust-analyzer")
    })?;
    ui.checkpoint("problem-listed")?;
    ui.click(&problem)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    ui.checkpoint("problem-opened")?;

    // `greeting` in `greeter::greeting("RetroWork")`, now on line 3.
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    ui.press("down")?;
    for _ in 0..29 {
        ui.press("right")?;
    }
    ui.expect_text_contains("doc.position", "Ln 3, Col 30")?;
    let mark = ui.trace_mark()?;
    until_answered(ui, |ui| ui.press("f12"), in_greeter)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.f12"),
            ("command.executed", "language-server.definition"),
        ],
    )?;
    ui.checkpoint("definition-opened")?;

    // Back returns to the call, Forward to the definition again.
    ui.press("alt-left")?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 30")?;
    ui.press("alt-right")?;
    ui.wait_for("the greeter library again", in_greeter)?;

    // From the definition, find the call on its new, unsaved line.
    let call = |cells: &str| {
        cells.starts_with("greeting\treference\t") && cells.ends_with("app/src/main.rs:3:29")
    };
    until_answered(
        ui,
        |ui| choose(ui, "go", "references"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, call),
    )?;
    ui.expect_selected(NAVIGATION_TAB, true)?;
    let reference = row_where(ui, NAVIGATION_ROW, call)?;
    ui.click(&reference)?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;
    ui.checkpoint("unsaved-reference-opened")?;

    let mark = ui.trace_mark()?;
    until_answered(
        ui,
        |ui| ui.press("shift-f12"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, call),
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.shift-f12"),
            ("command.executed", "language-server.references"),
        ],
    )?;
    ui.checkpoint("references-listed")?;
    let declaration = row_where(ui, NAVIGATION_ROW, |cells| {
        cells.ends_with("greeter/src/lib.rs:1:8")
    })?;
    ui.click(&declaration)?;
    ui.wait_for("the greeter library at its declaration", in_greeter)?;
    let reference = row_where(ui, NAVIGATION_ROW, call)?;
    ui.click(&reference)?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;
    // A listed result is a jump too.
    ui.press("alt-left")?;
    ui.wait_for("the greeter library before the result", in_greeter)?;
    ui.press("alt-right")?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;

    until_answered(ui, |ui| choose(ui, "go", "definition"), in_greeter)?;

    // Symbols of the greeter library, then those of `main.rs`.
    let greeting = |cells: &str| cells.starts_with("greeting\tFunction\t");
    until_answered(
        ui,
        |ui| ui.press("ctrl-shift-o"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, greeting),
    )?;
    ui.click(PROBLEMS_TAB)?;
    ui.expect_selected(NAVIGATION_TAB, false)?;
    ui.click(NAVIGATION_TAB)?;
    ui.expect_selected(NAVIGATION_TAB, true)?;
    // An edit to the library makes its listed symbol outdated.
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("// edited")?;
    let outdated = row_where(ui, NAVIGATION_ROW, |cells| {
        greeting(cells) && cells.ends_with("lib.rs:1 (outdated)")
    })?;
    ui.click(&outdated)?;
    ui.expect_text_contains(
        "status.message",
        "This result does not reflect the current text of lib.rs; run Document Symbols again",
    )?;
    ui.checkpoint("outdated-result-refused")?;

    ui.click(&main_tab)?;
    ui.expect_selected(&main_tab, true)?;
    let main_function = |cells: &str| cells == "main\tFunction\tapp/src/main.rs:2:4";
    until_answered(
        ui,
        |ui| choose(ui, "go", "symbols"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, main_function),
    )?;
    row_where(ui, NAVIGATION_ROW, |cells| {
        cells == "missing\tModule\tapp/src/main.rs:1:5"
    })?;
    let symbol = row_where(ui, NAVIGATION_ROW, main_function)?;
    ui.click(&symbol)?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 4")?;
    ui.checkpoint("symbol-opened")?;
    read_results_in_the_right_dock(ui)
}

/// Puts Navigation and then Problems in the right dock, which has the width it
/// starts with, and checks that each still shows what its rows are about and
/// opens it. Then both go back to the bottom dock.
fn read_results_in_the_right_dock(ui: &mut Ui<'_>) -> Outcome {
    panes::show_on_right_by_keyboard(ui, "language-server.locations", "Navigation")?;
    let symbol = expect_stacked(ui, NAVIGATION_ROW, "app/src/main.rs:1:5")?;
    ui.checkpoint("navigation-on-the-right")?;
    ui.click(&symbol)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 5")?;
    panes::show_on_right_by_keyboard(ui, "projects.problems", "Problems")?;
    let problem = expect_stacked(ui, PROBLEM_ROW, "unresolved module")?;
    ui.checkpoint("problems-on-the-right")?;
    ui.click(&problem)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    panes::toggle_on_right(ui, "projects.problems")?;
    panes::toggle_on_right(ui, "language-server.locations")?;
    ui.expect_absent("dock.right")?;
    ui.expect_present(NAVIGATION_TAB)?;
    ui.expect_present(PROBLEMS_TAB)
}

/// Waits for a row of the table in the right dock whose top cell contains
/// `text` and spans the dock beside the row's icon, above the other cells of
/// the row. Returns the row's element id.
fn expect_stacked(ui: &mut Ui<'_>, rows: &str, text: &str) -> Outcome<String> {
    let cells = rows.replace(".row.", ".stacked.");
    let snapshot = ui.wait_for(&format!("{text:?} in a row of stacked cells"), |snapshot| {
        (snapshot.with_prefix(&cells).iter()).any(|cell| cell.label.contains(text))
    })?;
    let top = (snapshot.with_prefix(&cells).into_iter())
        .find(|cell| cell.label.contains(text))
        .expect("the condition found it");
    let id = top.id.replace(".stacked.", ".row.");
    let dock = snapshot.find("dock.right").ok_or("no right dock")?.bounds;
    let row = snapshot.find(&id).ok_or(format!("no `{id}`"))?.bounds;
    if top.bounds.width < dock.width - 40. || row.height < top.bounds.height * 1.4 {
        return Err(format!(
            "{top:?} does not span {dock:?} at the top of {row:?}"
        ));
    }
    Ok(id)
}
