//! Problem Details opened from Problems with the pointer and the keyboard,
//! for a real Cargo error and real rust-analyzer diagnostics in two projects
//! whose files have the same names.

use crate::driver::{Outcome, Ui};

use super::{PROBLEMS_TAB, RUST_ANALYZER_PATIENCE, expect_task, reveal_project_item, row_where};

/// Opens a Cargo error and a rust-analyzer error in Problem Details.
pub const PROBLEM_DETAILS: &str = "problem-details";
/// Drops the Enter that opens a selected problem.
pub const DROPPED_PROBLEM_DETAILS: &str = "dropped-keyboard-opening-problem-details";

/// The two projects, each with its own `src/main.rs`.
pub const DETAILS_PROJECTS: [&str; 2] = ["fixtures/details-alpha", "fixtures/details-beta"];

const ROWS: &str = "view.projects.problems.row.";
const DETAILS: &str = "view.projects.problem-details.node.";
const DETAILS_TAB: &str = "dock.bottom.tab.projects.problem-details";
/// rust-analyzer's message for `area(2.5)` in both projects.
const ANALYZER_ERROR: &str = "expected u32, found f64";

fn node(project: usize, node: &str) -> String {
    format!("view.projects.tree.node.p{project}/{node}")
}

/// The labels of Problem Details, top to bottom, once `ready` holds for them.
/// A failure lists the labels shown last.
fn details(ui: &mut Ui<'_>, what: &str, ready: impl Fn(&[String]) -> bool) -> Outcome<Vec<String>> {
    let labels = |snapshot: &retrowork_workbench::semantics::UiSnapshot| {
        (snapshot.with_prefix(DETAILS).into_iter())
            .map(|row| row.label.clone())
            .collect::<Vec<_>>()
    };
    match ui.wait_for(what, |snapshot| ready(&labels(snapshot))) {
        Ok(snapshot) => Ok(labels(&snapshot)),
        Err(error) => {
            let shown = ui
                .wait_for("Problem Details", |_| true)
                .map(|snapshot| labels(&snapshot));
            Err(format!(
                "{error}\n  details: {:#?}",
                shown.unwrap_or_default()
            ))
        }
    }
}

/// Whether `labels` start with `expected`, each label starting with its part.
fn starts(labels: &[String], expected: &[&str]) -> bool {
    labels.len() >= expected.len()
        && (labels.iter().zip(expected)).all(|(label, part)| label.starts_with(part))
}

/// The element id of the Problem Details row whose label is `label`.
fn detail_row(ui: &mut Ui<'_>, label: &str) -> Outcome<String> {
    let snapshot = ui.wait_for(
        &format!("the `{label}` row of Problem Details"),
        |snapshot| (snapshot.with_prefix(DETAILS).iter()).any(|row| row.label == label),
    )?;
    let row = snapshot
        .with_prefix(DETAILS)
        .into_iter()
        .find(|row| row.label == label);
    Ok(row.expect("the condition found it").id.clone())
}

/// Turns the mouse wheel `notches` steps over Problem Details.
fn scroll_details(ui: &mut Ui<'_>, notches: i32) -> Outcome {
    let drawn = |snapshot: &retrowork_workbench::semantics::UiSnapshot| {
        (snapshot.with_prefix(DETAILS).into_iter()).find_map(|row| row.visible)
    };
    let snapshot = ui.wait_for("a row of Problem Details", |snapshot| {
        drawn(snapshot).is_some()
    })?;
    let row = drawn(&snapshot).expect("the condition found it");
    ui.scroll_at(row.center(), notches)
}

/// Waits until the selected source is the `main.rs` of `project`.
fn expect_main_selected(ui: &mut Ui<'_>, project: &str) -> Outcome {
    let file = format!("{project}/src/main.rs");
    ui.wait_for(&format!("`{file}` to be the selected source"), |snapshot| {
        (snapshot.with_prefix("doc.tab.projects.source:").iter())
            .any(|tab| tab.selected && tab.id.ends_with(&file))
    })?;
    Ok(())
}

/// Builds the first project to a real Cargo error, opens both `main.rs`
/// files, and waits until Problems lists rust-analyzer's error in each.
/// Returns the row of the Cargo error.
pub fn prepare_problem_details(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.allowing(RUST_ANALYZER_PATIENCE, build_and_analyze)
}

fn build_and_analyze(ui: &mut Ui<'_>) -> Outcome<String> {
    for (project, name) in [(2, "details-beta"), (1, "details-alpha")] {
        let target = node(project, &format!("target:{name}:bin:{name}"));
        reveal_project_item(ui, &target)?;
        ui.double_click(&target)?;
        expect_main_selected(ui, name)?;
    }
    ui.click(&node(1, "project"))?;
    ui.click("menu.run")?;
    ui.click("menu.run.build")?;
    expect_task(ui, "Build details-alpha: failed")?;
    ui.click(PROBLEMS_TAB)?;
    ui.expect_selected(PROBLEMS_TAB, true)?;
    analyzer_rows(ui)?;
    row_where(ui, ROWS, |cells| {
        cells == "error\tmismatched types\tsrc/main.rs:5:22\tCargo"
    })
}

/// The rows of rust-analyzer's error in the first and the second project.
fn analyzer_rows(ui: &mut Ui<'_>) -> Outcome<(String, String)> {
    let alpha = row_where(ui, ROWS, |cells| {
        cells == format!("error\t{ANALYZER_ERROR}\tsrc/main.rs:5:22\trust-analyzer")
    })?;
    Ok((alpha, row_where(ui, ROWS, is_beta)?))
}

/// Whether the cells are of rust-analyzer's error in the second project.
fn is_beta(cells: &str) -> bool {
    cells.starts_with(&format!("error\t{ANALYZER_ERROR}\t"))
        && cells.ends_with("details-beta/src/main.rs:5:22\trust-analyzer")
}

/// Selects the second project's analyzer error with the arrow keys, starting
/// from the first project's.
pub fn select_problem_by_keyboard(ui: &mut Ui<'_>) -> Outcome {
    let (alpha, beta) = analyzer_rows(ui)?;
    let index = |id: &str| {
        id.rsplit('.')
            .next()
            .and_then(|row| row.parse::<usize>().ok())
    };
    let (Some(from), Some(to)) = (index(&alpha), index(&beta)) else {
        return Err(format!("unexpected Problems rows {alpha} and {beta}"));
    };
    ui.click(&alpha)?;
    ui.expect_selected(&alpha, true)?;
    let (key, presses) = if to > from {
        ("down", to - from)
    } else {
        ("up", from - to)
    };
    ui.press_repeatedly(key, presses)?;
    ui.expect_selected(&beta, true)
}

/// Opens the selected problem with Enter.
pub fn open_problem_by_enter(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "enter"),
            ("view.activated", "projects.problem-details"),
        ],
    )?;
    ui.expect_selected(DETAILS_TAB, true)
}

/// Checks that dropped input left Problem Details closed.
pub fn expect_problem_details_closed(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_selected(DETAILS_TAB, false)
}

/// With both projects open and the first one active:
///
/// - builds it, and Problems lists Cargo's errors before rust-analyzer's
///   notes about inactive code;
/// - double-clicks Cargo's error and reads its project, source, code, the
///   labels of its spans, its note and help, and rustc's text line for line,
///   then opens the note's place, reads the help and suggestion of the
///   second error, and scrolls to rustc's explanation of its code;
/// - selects the analyzer's error in the second project's `main.rs` with the
///   keyboard and opens it with Enter, showing that project, the code and its
///   explanation page;
/// - after an edit makes rust-analyzer report again and a rebuild replaces
///   Cargo's problems, the details and their place still belong to the
///   second project.
pub fn exercise_problem_details(ui: &mut Ui<'_>) -> Outcome {
    let cargo = prepare_problem_details(ui)?;
    let notes = ui.wait_for("rust-analyzer's notes after every error", |snapshot| {
        let rows = snapshot.with_prefix(ROWS);
        let severities: Vec<_> = (rows.iter())
            .filter_map(|row| row.value.as_deref()?.split('\t').next())
            .collect();
        severities.contains(&"note")
            && severities
                .windows(2)
                .all(|pair| pair[0] == "error" || pair[1] != "error")
    })?;
    if notes.with_prefix(ROWS).first().map(|row| &row.id) != Some(&cargo) {
        return Err("Cargo's first error is not the first row of Problems".into());
    }
    ui.checkpoint("errors-before-notes")?;

    let mark = ui.trace_mark()?;
    ui.double_click(&cargo)?;
    ui.expect_trace(mark, &[("view.activated", "projects.problem-details")])?;
    ui.expect_selected(DETAILS_TAB, true)?;
    details(ui, "the Cargo error's details", |labels| {
        starts(
            labels,
            &[
                "error: mismatched types",
                "Project: details-alpha (",
                "Source: Cargo",
                "Location: src/main.rs:5:22",
                "Code: E0308",
                "src/main.rs:5:22: expected `u32`, found floating-point number",
                "src/main.rs:5:17: arguments to this function are incorrect",
                "src/main.rs:10:4: note: function defined here",
                "Output of Cargo:",
                "error[E0308]: mismatched types",
                "  --> src/main.rs:5:22",
            ],
        ) && labels
            .iter()
            .any(|label| label == "note: function defined here")
            && labels
                .iter()
                .any(|label| label.ends_with("^^^ expected `u32`, found floating-point number"))
    })?;
    ui.checkpoint("cargo-error-details")?;
    let row = detail_row(ui, "src/main.rs:10:4: note: function defined here")?;
    ui.click(&row)?;
    ui.expect_text_contains("doc.position", "Ln 10, Col 4")?;
    ui.checkpoint("note-opened")?;

    ui.click(PROBLEMS_TAB)?;
    let second = row_where(ui, ROWS, |cells| {
        cells == "error\tmismatched types\tsrc/main.rs:6:24\tCargo"
    })?;
    ui.double_click(&second)?;
    details(ui, "the second Cargo error's help", |labels| {
        let help = "help: try using a conversion method: `.to_string()`";
        starts(
            labels,
            &[
                "error: mismatched types",
                "Project: details-alpha (",
                "Source: Cargo",
            ],
        ) && labels
            .iter()
            .any(|label| label == "Location: src/main.rs:6:24")
            && labels.iter().any(|label| label.ends_with(help))
    })?;
    ui.checkpoint("cargo-help-details")?;
    // rustc's explanation of the code follows its text.
    scroll_details(ui, 30)?;
    ui.wait_for("rustc's explanation of E0308", |snapshot| {
        (snapshot
            .with_prefix(&format!("{DETAILS}explanation."))
            .iter())
        .any(|row| {
            row.label
                .contains("expected an expression of a different type")
        })
    })?;
    ui.checkpoint("cargo-explanation")?;
    scroll_details(ui, -30)?;

    ui.click(PROBLEMS_TAB)?;
    select_problem_by_keyboard(ui)?;
    open_problem_by_enter(ui)?;
    let beta_details = [
        format!("error: {ANALYZER_ERROR}"),
        "Project: details-beta (".into(),
        "Source: rust-analyzer".into(),
        "Location: src/main.rs:5:22".into(),
        "Code: E0308".into(),
        "Explanation: https://doc.rust-lang.org/stable/error_codes/E0308.html".into(),
    ];
    let beta_details: Vec<_> = beta_details.iter().map(String::as_str).collect();
    details(ui, "the second project's analyzer error", |labels| {
        starts(labels, &beta_details)
    })?;
    ui.checkpoint("language-server-details")?;

    // rust-analyzer reports again after an edit below the error, and a
    // rebuild replaces Cargo's problems.
    let row = detail_row(ui, "Location: src/main.rs:5:22")?;
    ui.click(&row)?;
    expect_main_selected(ui, "details-beta")?;
    ui.expect_text_contains("doc.position", "Ln 5, Col 22")?;
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("// edited")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.click("menu.run")?;
    ui.click("menu.run.build")?;
    expect_task(ui, "Build details-alpha: failed")?;
    ui.click(DETAILS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        details(ui, "the same details after the refresh", |labels| {
            starts(labels, &beta_details)
        })
    })?;
    let row = detail_row(ui, "Location: src/main.rs:5:22")?;
    ui.click(&row)?;
    expect_main_selected(ui, "details-beta")?;
    ui.expect_text_contains("doc.position", "Ln 5, Col 22")?;
    ui.click(PROBLEMS_TAB)?;
    ui.wait_for("the second project's error still selected", |snapshot| {
        (snapshot.with_prefix(ROWS).iter())
            .any(|row| row.selected && row.value.as_deref().is_some_and(is_beta))
    })?;
    ui.checkpoint("details-after-refresh")?;
    ui.click("doc.source")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.save-state", "Saved")
}
