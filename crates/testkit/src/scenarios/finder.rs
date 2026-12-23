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

/// Types `text` into the Find File filter and waits for the finished list to
/// show exactly `count` files.
fn find_files(ui: &mut Ui<'_>, text: &str, count: usize) -> Outcome {
    ui.click("doc.filter")?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.expect_text("doc.filter", text)?;
    ui.wait_for("a finished file search", |snapshot| {
        snapshot
            .text("doc.summary")
            .is_some_and(|summary| summary.contains("files |"))
    })?;
    ui.expect_count("doc.row.", count).map(drop)
}

/// Records a checkpoint after requiring that the Find File summary, when it
/// is shown, does not report lost change notifications: a quiet index is
/// not rereading in a loop.
fn finder_checkpoint(ui: &mut Ui<'_>, name: &str) -> Outcome {
    let snapshot = ui.wait_for("a drawn window", |_| true)?;
    if let Some(summary) = snapshot.text("doc.summary")
        && summary.contains("were lost")
    {
        return Err(format!(
            "the file list reports lost notifications: {summary}"
        ));
    }
    ui.checkpoint(name)
}

/// Requires that one request to open a file ran the command once and failed
/// nowhere, as a keystroke that also submits the filter would.
fn opened_once_by_command(ui: &mut Ui<'_>, mark: u64) -> Outcome {
    ui.expect_no_trace(mark, "command.failed")?;
    ui.expect_trace_count(mark, "command.executed", "finder.open", 1)
}

/// Runs a Tools menu item by pointer.
fn tools_item(ui: &mut Ui<'_>, item: &str) -> Outcome {
    ui.click("menu.tools")?;
    ui.click(&format!("menu.tools.{item}"))
}

/// The Find File workflow for the projects `alpha` and `beta`, which are
/// already open and each hold `src/reader.rs`. `alpha` also has a generated
/// file and an `ignored.rs` that its `.gitignore` hides, which the caller must
/// have created before the project was opened. Every Find File control is operated.
pub fn search_and_open_files(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "reader", 2)?;
    let snapshot = ui.expect_count("doc.row.", 2)?;
    let rows: Vec<&str> = snapshot
        .with_prefix("doc.row.")
        .iter()
        .filter_map(|row| snapshot.text(&row.id))
        .collect();
    if !(rows.iter().any(|row| row.contains("alpha"))
        && rows.iter().any(|row| row.contains("beta")))
    {
        return Err(format!("equal names must show their projects: {rows:?}"));
    }
    ui.click("doc.row.1")?;
    ui.expect_selected("doc.row.1", true)?;
    ui.press("alt-up")?;
    ui.expect_selected("doc.row.0", true)?;
    ui.press("alt-down")?;
    ui.expect_selected("doc.row.1", true)?;
    finder_checkpoint(ui, "duplicate-names-by-project")?;

    find_files(ui, "reader beta", 1)?;
    ui.expect_text_contains("doc.row.0", "beta")?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.source", "beta source")?;
    ui.expect_no_trace(mark, "command.failed")?;
    finder_checkpoint(ui, "opened-by-enter")?;

    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "ignored", 0)?;
    find_files(ui, "schema", 0)?;
    ui.expect_text_contains("doc.summary", "generated excluded")?;
    ui.press("ctrl-shift-g")?;
    ui.expect_count("doc.row.", 1)?;
    ui.expect_text_contains("doc.row.0", "Generated")?;
    ui.expect_text_contains("doc.summary", "generated included")?;
    finder_checkpoint(ui, "generated-included")?;
    tools_item(ui, "include-generated-sources")?;
    ui.expect_count("doc.row.", 0)?;
    ui.expect_text_contains("doc.summary", "generated excluded")?;

    find_files(ui, "reader", 2)?;
    ui.click("doc.row.1")?;
    tools_item(ui, "previous-result")?;
    ui.expect_selected("doc.row.0", true)?;
    tools_item(ui, "next-result")?;
    ui.expect_selected("doc.row.1", true)?;
    let mark = ui.trace_mark()?;
    tools_item(ui, "open-selected-file")?;
    ui.expect_text_contains("doc.source", "source")?;
    opened_once_by_command(ui, mark)?;
    finder_checkpoint(ui, "opened-by-menu")?;

    tools_item(ui, "find-file")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "reader alpha", 1)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-enter")?;
    ui.expect_text_contains("doc.source", "alpha source")?;
    opened_once_by_command(ui, mark)?;
    ui.press("ctrl-p")?;
    find_files(ui, "reader beta", 1)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-enter")?;
    ui.expect_text_contains("doc.source", "beta source")?;
    opened_once_by_command(ui, mark)?;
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
    ui.press("ctrl-shift-r")?;
    ui.press("ctrl-p")?;
    ui.expect_count("doc.row.", 1)?;
    tools_item(ui, "refresh-file-list")?;
    ui.expect_count("doc.row.", 1)?;
    finder_checkpoint(ui, "shared-documents-and-refresh")
}

pub(super) const BETA_READER: &str = "fixtures/finder-beta/src/reader.rs";

/// Opens `project`'s `reader.rs` with Find File.
fn find_reader(ui: &mut Ui<'_>, project: &str) -> Outcome {
    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, &format!("reader {project}"), 1)?;
    ui.press("ctrl-enter")?;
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
