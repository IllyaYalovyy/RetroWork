//! Find in Projects: queries, filters, unsaved edits, results and stopped searches.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "project-text-search",
    proves: "Find in Projects searches current and all projects, filters text and paths, searches unsaved edits, opens a match with history, and removes results on close",
    run: NativeRun::PausedSearch(project_text_search),
    checkpoints: &[
        "search-projects-opened",
        "first-search-hit",
        "unsaved-match",
        "jumped-to-match",
        "all-projects",
        "oversized-paste",
        "retained-query",
        "stopped-search",
        "project-closed",
    ],
};

/// Private marker used to pause a result batch before delivery.
pub const SEARCH_PAUSE: &str = "pause-search";

const SEARCH_QUERY: &str = "doc.project-search.query";

const SEARCH_INCLUDE: &str = "doc.project-search.include";

const SEARCH_EXCLUDE: &str = "doc.project-search.exclude";

const SEARCH_START: &str = "doc.project-search.start";

const SEARCH_SUMMARY: &str = "doc.project-search.summary";

const REPLACE_APPLY: &str = "doc.project-replace.apply";

/// Clicks confirmation and requires that the actual control received the input.
pub fn confirm_project_replacement(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(REPLACE_APPLY)?;
    ui.expect_trace(mark, &[("ui.activate", REPLACE_APPLY)])
}

fn project_text_search(ui: &mut Ui<'_>) -> Outcome {
    prepare_project_text_search(ui)?;
    ui.checkpoint("search-projects-opened")?;
    search_projects_with_input(ui)
}

/// Opens the native search document using the global shortcut after projects are open.
pub fn open_project_text_search(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-f")?;
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-shift-f")])?;
    ui.expect_focused(SEARCH_QUERY)
}

/// Opens the pair of projects for text search.
pub fn prepare_project_text_search(ui: &mut Ui<'_>) -> Outcome {
    open_finder_projects(ui)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    expect_label(ui, &project_node("project"), "alpha (Files)")?;
    expect_label(ui, "view.projects.tree.node.p2/project", "beta (Files)")
}

fn search_projects_with_input(ui: &mut Ui<'_>) -> Outcome {
    open_project_text_search(ui)?;
    ui.type_text("source")?;
    ui.expect_text(SEARCH_QUERY, "source")?;
    ui.press("enter")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 1 match in 1 file")?;
    ui.expect_text_contains("doc.project-search.file.0", "beta / src/reader.rs")?;
    let mark = ui.trace_mark()?;
    ui.click("doc.project-search.match.1")?;
    ui.expect_trace(mark, &[("document.opened", BETA_READER)])?;
    expect_active_source(ui, BETA_READER)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 6 ")?;
    ui.expect_text("doc.source", "beta source")?;
    ui.checkpoint("first-search-hit")?;
    expect_document(ui, "beta source\n")?;
    ui.press("ctrl-a")?;
    ui.type_text("beta source")?;
    ui.press("end")?;
    ui.press("enter")?;
    ui.type_text("x TOKEN token TOKENS")?;
    place_cursor(ui, 1, 1)?;

    ui.click("menu.edit")?;
    ui.click("menu.edit.find-in-projects")?;
    ui.expect_focused(SEARCH_QUERY)?;
    set_search_field(ui, SEARCH_QUERY, "T.KEN")?;
    for id in ["regex", "case", "word", "all"] {
        let control = format!("doc.project-search.{id}");
        ui.click(&control)?;
        ui.expect_selected(&control, true)?;
    }
    set_search_field(ui, SEARCH_INCLUDE, "src/*.rs")?;
    set_search_field(ui, SEARCH_EXCLUDE, "**/reader.rs")?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 0 matches in 0 files")?;

    set_search_field(ui, SEARCH_EXCLUDE, "**/unused.rs")?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 1 match in 1 file")?;
    ui.expect_text_contains("doc.project-search.match.1", "2:3  x TOKEN token TOKENS")?;
    ui.checkpoint("unsaved-match")?;
    ui.click("doc.project-search.match.1")?;
    expect_active_source(ui, BETA_READER)?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 3 ")?;
    ui.checkpoint("jumped-to-match")?;
    ui.press("alt-left")?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;

    open_project_text_search(ui)?;
    for id in ["regex", "case", "word"] {
        let control = format!("doc.project-search.{id}");
        ui.click(&control)?;
        ui.expect_selected(&control, false)?;
    }
    set_search_field(ui, SEARCH_QUERY, "source")?;
    set_search_field(ui, SEARCH_INCLUDE, "")?;
    set_search_field(ui, SEARCH_EXCLUDE, "")?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 2 matches in 2 files")?;
    ui.click("doc.project-search.generated")?;
    ui.expect_selected("doc.project-search.generated", true)?;
    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 3 matches in 3 files")?;
    ui.checkpoint("all-projects")?;

    oversize_search_paste(ui)?;
    stop_active_search(ui)?;

    ui.click(SEARCH_START)?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 3 matches in 3 files")?;
    ui.click("menu.file")?;
    ui.click("menu.file.close-project")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "2 matches in 2 files")?;
    ui.expect_count("doc.project-search.file.", 2)?;
    ui.checkpoint("project-closed")
}

fn oversize_search_paste(ui: &mut Ui<'_>) -> Outcome {
    const WARNING: &str = "doc.project-search.field-warning";
    const LIMIT: &str = "Search text and each glob field are limited to 4,096 bytes";
    let text = format!("oversized-paste{}", "x".repeat(32 * 1024));
    ui.change_file("search-paste.txt", FileChange::Write(&text))?;
    ui.press("ctrl-alt-o")?;
    ui.choose_file(Some("search-paste.txt"))?;
    ui.expect_text_contains("doc.source", "oversized-paste")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.press("ctrl-c")?;
    open_project_text_search(ui)?;
    for (field, original) in [
        (SEARCH_QUERY, "source"),
        (SEARCH_INCLUDE, ""),
        (SEARCH_EXCLUDE, ""),
    ] {
        ui.click(field)?;
        ui.press("ctrl-a")?;
        ui.press("ctrl-v")?;
        ui.expect_text(WARNING, LIMIT)?;
        ui.expect_text(field, original)?;
        if field == SEARCH_QUERY {
            ui.checkpoint("oversized-paste")?;
            ui.change_file(SEARCH_PAUSE, FileChange::Write("armed"))?;
            ui.press("enter")?;
            ui.expect_file(SEARCH_PAUSE, "paused")?;
            ui.expect_text_contains(SEARCH_SUMMARY, "Searching… · 1 match in 1 file")?;
            ui.expect_text(WARNING, LIMIT)?;
            ui.change_file(SEARCH_PAUSE, FileChange::Remove)?;
            ui.expect_text_contains(SEARCH_SUMMARY, "Search complete · 3 matches in 3 files")?;
            ui.expect_text(WARNING, LIMIT)?;
            ui.checkpoint("retained-query")?;
        }
        set_search_field(ui, field, "ok")?;
        ui.expect_absent(WARNING)?;
        set_search_field(ui, field, original)?;
    }
    Ok(())
}

fn stop_active_search(ui: &mut Ui<'_>) -> Outcome {
    const FIRST_MATCH: &str = "doc.project-search.match.1";
    ui.change_file(SEARCH_PAUSE, FileChange::Write("armed"))?;
    ui.click(SEARCH_START)?;
    ui.expect_file(SEARCH_PAUSE, "paused")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Searching… · 1 match in 1 file")?;
    let retained = ui.visible(FIRST_MATCH)?.label;
    let mark = ui.trace_mark()?;
    ui.click("doc.project-search.stop")?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Stopped · 1 match in 1 file")?;
    ui.change_file(SEARCH_PAUSE, FileChange::Remove)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "doc.project-search.stop"),
            ("project-search.delivery", "released"),
        ],
    )?;
    ui.expect_text_contains(SEARCH_SUMMARY, "Stopped · 1 match in 1 file")?;
    ui.expect_text(FIRST_MATCH, &retained)?;
    ui.expect_count("doc.project-search.match.", 1)?;
    ui.checkpoint("stopped-search")
}

fn set_search_field(ui: &mut Ui<'_>, id: &str, text: &str) -> Outcome {
    ui.click(id)?;
    ui.press("ctrl-a")?;
    if text.is_empty() {
        ui.press("backspace")?;
    } else {
        ui.type_text(text)?;
    }
    ui.expect_text(id, text)
}
