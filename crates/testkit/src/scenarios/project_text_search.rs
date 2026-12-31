//! Find in Projects: a list that follows what is typed, in one project and in
//! all of them, with the text that was not saved.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "project-text-search",
    proves: "Find in Projects lists the matches of what is typed, also in unsaved text and in all open projects, shows each place without leaving the list, and Back leads to where the search began",
    crates: &[
        "retrowork-editor",
        "retrowork-file-finder",
        "retrowork-projects",
    ],
    run: NativeRun::Fresh(project_text_search),
    checkpoints: &[
        "first-match",
        "unsaved-match",
        "all-projects",
        "project-closed",
    ],
};

const QUERY: &str = "view.finder.search.field.query";
const FILES: &str = "view.finder.search.field.files";
const SCOPE: &str = "view.finder.search.field.scope";
const SUMMARY: &str = "view.finder.search.summary";

/// The row of a file, or of one of its lines.
fn found(name: &str) -> String {
    format!("view.finder.search.node.{name}")
}

fn project_text_search(ui: &mut Ui<'_>) -> Outcome {
    open_finder_projects(ui)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-f")?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-shift-f")])?;
    ui.expect_focused(QUERY)?;
    ui.type_text("source")?;
    ui.expect_text(SUMMARY, "1 match in 1 file")?;
    ui.press("enter")?;
    ui.expect_focused(&found("src/reader.rs:1"))?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 6")?;
    ui.checkpoint("first-match")?;

    // Another Enter goes to work there.
    ui.press("enter")?;
    expect_active_source(ui, BETA_READER)?;
    ui.press("end")?;
    ui.press("enter")?;
    ui.type_text("x TOKEN token TOKENS")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 21")?;
    ui.click("menu.edit")?;
    ui.click("menu.edit.find-in-projects")?;
    ui.expect_focused(QUERY)?;
    switch(ui, &["regex", "case", "word"], true)?;
    set(ui, QUERY, "T.KEN")?;
    set(ui, FILES, "*.rs, !reader.rs")?;
    ui.expect_text("view.finder.search.empty", "No matches")?;
    set(ui, FILES, "src/*.rs")?;
    ui.expect_text(SUMMARY, "1 match in 1 file")?;
    ui.expect_text_contains(&found("src/reader.rs:2"), "leaf")?;
    ui.checkpoint("unsaved-match")?;
    ui.press("down")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 3")?;
    ui.press("alt-left")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 21")?;

    ui.press("ctrl-shift-f")?;
    ui.expect_focused(QUERY)?;
    switch(ui, &["regex", "case", "word"], false)?;
    set(ui, QUERY, "source")?;
    set(ui, FILES, "")?;
    ui.click(SCOPE)?;
    ui.click(&format!("{SCOPE}.2"))?;
    ui.expect_text(SUMMARY, "2 matches in 2 files")?;
    ui.visible(&found("alpha/src/reader.rs:1"))?;
    ui.visible(&found("beta/src/reader.rs:1"))?;
    switch(ui, &["generated"], true)?;
    ui.expect_text(SUMMARY, "3 matches in 3 files")?;
    ui.checkpoint("all-projects")?;

    ui.click("menu.file")?;
    ui.click("menu.file.close-project")?;
    // Its source has the text that was never saved.
    ui.expect_text_contains("dialog.close-project.message", "src/reader.rs")?;
    ui.click("dialog.close-project.confirm")?;
    ui.expect_text(SUMMARY, "2 matches in 2 files")?;
    ui.visible(&found("generated/schema.rs:1"))?;
    ui.visible(&found("src/reader.rs:1"))?;
    ui.checkpoint("project-closed")
}

/// Presses these buttons beside the text to look for.
fn switch(ui: &mut Ui<'_>, options: &[&str], on: bool) -> Outcome {
    for option in options {
        let button = format!("view.finder.search.field.{option}");
        ui.click(&button)?;
        ui.expect_selected(&button, on)?;
    }
    Ok(())
}

/// Types `text` in place of what is in the field `id`.
fn set(ui: &mut Ui<'_>, id: &str, text: &str) -> Outcome {
    ui.click(id)?;
    ui.press("ctrl-a")?;
    if text.is_empty() {
        ui.press("backspace")?;
    } else {
        ui.type_text(text)?;
    }
    ui.expect_text(id, text)
}
