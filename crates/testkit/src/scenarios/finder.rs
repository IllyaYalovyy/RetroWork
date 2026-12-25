//! Find File over two projects and the navigation history between them.

use super::*;

/// Opens the two finder fixture projects. The ignored file that `alpha`'s
/// ignore rule hides is created first: the fixture's own ignore rule keeps
/// it out of version control, so it cannot ship with the fixture.
pub(super) fn open_finder_projects(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file(
        "fixtures/finder-alpha/ignored.rs",
        FileChange::Write("ignored source\n"),
    )?;
    for (directory, name) in [
        ("fixtures/finder-alpha", "alpha"),
        ("fixtures/finder-beta", "beta"),
    ] {
        let mark = ui.trace_mark()?;
        request_open_folder(ui)?;
        ui.choose_folder(Some(directory))?;
        ui.expect_trace(
            mark,
            &[("dialog.closed", "folder"), ("project.opened", name)],
        )?;
    }
    Ok(())
}

/// The search field of Find File.
const QUERY: &str = "view.finder.files.query";
/// Starts the id of each file in the list.
const ROW: &str = "view.finder.files.row.";

/// Types `text` into the open list of files and waits until it shows exactly
/// `count` of them.
fn find_files(ui: &mut Ui<'_>, text: &str, count: usize) -> Outcome {
    ui.expect_focused(QUERY)?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.expect_text(QUERY, text)?;
    ui.expect_text_contains("view.finder.files.summary", " files")?;
    ui.expect_count(ROW, count).map(drop)
}

/// Presses Enter in the list and waits for the file with `text`.
fn open_highlighted(ui: &mut Ui<'_>, text: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_absent(QUERY)?;
    ui.expect_text_contains("doc.source", text)?;
    ui.expect_focused("doc.source")?;
    ui.expect_no_trace(mark, "command.failed")
}

/// The Find File workflow for the projects `alpha` and `beta`, which are
/// already open and each hold `src/reader.rs`. `alpha` also has a generated
/// file and an `ignored.rs` that its `.gitignore` hides, which the caller must
/// have created before the project was opened.
pub fn search_and_open_files(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-p")?;
    find_files(ui, "reader", 2)?;
    let snapshot = ui.expect_count(ROW, 2)?;
    let rows: Vec<&str> = snapshot
        .with_prefix(ROW)
        .iter()
        .filter_map(|row| snapshot.text(&row.id))
        .collect();
    if rows != ["src alpha", "src beta"] {
        return Err(format!("equal names must show their projects: {rows:?}"));
    }
    let (first, second) = (format!("{ROW}0"), format!("{ROW}1"));
    ui.expect_selected(&first, true)?;
    ui.press("down")?;
    ui.expect_selected(&second, true)?;
    ui.checkpoint("duplicate-names-by-project")?;
    open_highlighted(ui, "beta source")?;

    ui.press("ctrl-p")?;
    find_files(ui, "ignored", 0)?;
    find_files(ui, "schema", 0)?;
    let generated = "view.finder.files.command.finder.generated";
    ui.press("ctrl-shift-g")?;
    ui.expect_count(ROW, 1)?;
    ui.expect_text_contains(&first, "generated")?;
    ui.expect_selected(generated, true)?;
    ui.checkpoint("generated-included")?;
    ui.click(generated)?;
    ui.expect_count(ROW, 0)?;
    find_files(ui, "reader alpha", 1)?;
    ui.click(&first)?;
    ui.expect_absent(QUERY)?;
    ui.expect_text_contains("doc.source", "alpha source")?;

    // Without any text the file that was used before is offered.
    choose(ui, "go", "find-file")?;
    ui.expect_text("view.finder.files.summary", "Files used last")?;
    ui.expect_text(&first, "src beta")?;
    open_highlighted(ui, "beta source")?;
    let snapshot = ui.wait_for("one source tab per file", |_| true)?;
    let tabs = snapshot
        .with_prefix("doc.tab.projects.source:")
        .iter()
        .filter(|tab| !tab.id.ends_with(".close"))
        .count();
    if tabs != 2 {
        return Err(format!(
            "reopening a file must reuse its tab, found {tabs} tabs"
        ));
    }
    ui.press("ctrl-p")?;
    ui.expect_focused(QUERY)?;
    ui.press("escape")?;
    ui.expect_absent(QUERY)?;
    ui.expect_focused("doc.source")
}

pub(super) const BETA_READER: &str = "fixtures/finder-beta/src/reader.rs";

/// Opens `project`'s `reader.rs` with Find File.
fn find_reader(ui: &mut Ui<'_>, project: &str) -> Outcome {
    ui.press("ctrl-p")?;
    find_files(ui, &format!("reader {project}"), 1)?;
    ui.press("enter")?;
    expect_place(ui, project, 1, 1)
}

/// Waits until the editor shows `project`'s numbered text with the cursor at
/// `line` and `column`.
fn expect_place(ui: &mut Ui<'_>, project: &str, line: usize, column: usize) -> Outcome {
    let position = format!("Ln {line}, Col {column} ");
    let text = format!("{project} line {line}");
    ui.wait_for(
        &format!("`doc.position` {position}in {project}"),
        |snapshot| {
            (snapshot.text("doc.position")).is_some_and(|shown| shown.contains(&position))
                && snapshot.text("doc.source") == Some(text.as_str())
        },
    )
    .map(drop)
}

/// With both finder fixture projects open and their readers numbered, makes
/// the jumps [`walk_navigation_history`] walks back over.
pub fn jump_between_readers(ui: &mut Ui<'_>) -> Outcome {
    find_reader(ui, "alpha")?;
    go_to(ui, "40:3", "Ln 40, Col 3", "alpha line 40")?;
    find_reader(ui, "beta")
}

/// After [`jump_between_readers`], walks back to the start and forward
/// again by shortcut and by menu, ending at `alpha` line 40.
pub fn walk_navigation_history(ui: &mut Ui<'_>) -> Outcome {
    ui.press("alt-left")?;
    expect_place(ui, "alpha", 40, 3)?;
    ui.checkpoint("back-by-shortcut")?;
    ui.press("alt-left")?;
    expect_place(ui, "alpha", 1, 1)?;
    ui.press("alt-right")?;
    expect_place(ui, "alpha", 40, 3)?;
    let mark = ui.trace_mark()?;
    choose(ui, "go", "forward")?;
    expect_place(ui, "beta", 1, 1)?;
    ui.expect_trace_count(mark, "command.executed", "editor.forward", 1)?;
    ui.checkpoint("forward-by-menu")?;
    let mark = ui.trace_mark()?;
    choose(ui, "go", "back")?;
    expect_place(ui, "alpha", 40, 3)?;
    ui.expect_trace_count(mark, "command.executed", "editor.back", 1)
}
