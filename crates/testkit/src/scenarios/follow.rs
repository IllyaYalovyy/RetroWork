//! The left navigation views follow the active file.

use super::*;

/// Opens, switches and jumps between files of two projects.
pub const FOLLOW_FILE: &str = "follow-active-file";
/// Drops the click on the other project's tab.
pub const DROPPED_FOLLOWED_TAB: &str = "dropped-pointer-switching-followed-file";
/// Lands that click on the tab to its left, which shows a file of the same
/// name.
pub const MISAIMED_FOLLOWED_TAB: &str = "misaimed-pointer-switching-followed-file";

const PROJECTS: &str = "view.projects.tree.node.";
const FILES: &str = "view.projects.files.node.";
const CHANGES: &str = "view.git.changes.node.";
const CHANGED: &str = "alpha/src/shapes/circle.rs";
const CLEAN: &str = "beta/src/shapes/circle.rs";
const CHANGED_ROW: &str = "p1/source-trees/target:alpha:lib:alpha/mod/shapes:1/circle:1";
const CLEAN_ROW: &str = "p2/source-trees/target:beta:lib:beta/mod/shapes:1/circle:1";
const PARENT: &str = "alpha/src/shapes/mod.rs";
const PARENT_ROW: &str = "p1/source-trees/target:alpha:lib:alpha/mod/shapes:1";
const CREATED: &str = "alpha/src/shapes/fresh.rs";
const CREATED_ROW: &str = "p1/source-trees/target:alpha:lib:alpha/mod/shapes:1/fresh:1";
const INACTIVE: &str = "alpha/src/extra.rs";
const INACTIVE_ROW: &str = "p1/source-trees/target:alpha:lib:alpha/mod/extra:1";
const MAIN: &str = "alpha/src/main.rs";
const MAIN_ROW: &str = "p1/target:alpha:bin:alpha";
const LIBRARY_ROW: &str = "p1/target:alpha:lib:alpha";

/// Writes two packages whose files have the same names. One file of each
/// differs from its last commit.
pub fn seed_follow(directory: &Path) -> Outcome {
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().expect("a fixture file has a parent"))
            .and_then(|()| std::fs::write(path, text))
            .map_err(|error| format!("write {}: {error}", path.display()))
    };
    for (name, changed) in [("alpha", "src/shapes/circle.rs"), ("beta", "src/main.rs")] {
        let root = directory.join(name);
        for (file, text) in [
            (
                ".retrowork/project.toml",
                format!("version = 1\nname = \"{name}\"\nprovider = \"cargo\"\n"),
            ),
            (".gitignore", "/target\n/Cargo.lock\n".into()),
            (
                "Cargo.toml",
                format!(
                    "[package]\nname = \"{name}\"\nedition = \"2024\"\n\n\
                     [features]\nextra = []\n\n[workspace]\n"
                ),
            ),
            (
                "src/lib.rs",
                "pub mod shapes;\n\n#[cfg(feature = \"extra\")]\npub mod extra;\n".into(),
            ),
            ("src/extra.rs", "pub struct Extra;\n".into()),
            (
                "src/main.rs",
                format!("fn main() {{\n    {name}::shapes::circle::area(2);\n}}\n"),
            ),
            ("src/shapes/mod.rs", "pub mod circle;\n".into()),
            (
                "src/shapes/circle.rs",
                "pub struct Circle;\n\npub fn area(radius: u32) -> u32 {\n    3 * radius * radius\n}\n"
                    .into(),
            ),
        ] {
            write(&root.join(file), &text)?;
        }
        for args in [
            &["init", "-b", "main"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=RetroWork",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-m",
                "Create fixture",
            ],
        ] {
            git_fixture(&root, args)?;
        }
        let path = root.join(changed);
        let text = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
        write(&path, &format!("{text}// changed\n"))?;
    }
    Ok(())
}

/// Waits until the row of `tree` whose id ends with `row` is its only
/// selected one and is drawn in full, or until no row is selected.
pub(super) fn expect_current(ui: &mut Ui<'_>, tree: &str, row: Option<&str>) -> Outcome {
    let what = format!("`{tree}` to show {row:?} as the current row");
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(&what, |snapshot| {
            let rows = snapshot.with_prefix(tree);
            let current: Vec<_> = rows.iter().filter(|node| node.selected).collect();
            match (current.as_slice(), row) {
                ([], None) => !rows.is_empty(),
                ([node], Some(row)) => {
                    node.id.ends_with(row)
                        && (node.visible)
                            .is_some_and(|seen| seen.height >= node.bounds.height - 0.5)
                }
                _ => false,
            }
        })
    })
    .map(drop)
}

/// Waits until `name` is the only selected symbol in Outline.
fn expect_symbol(ui: &mut Ui<'_>, name: &str) -> Outcome {
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(&format!("Outline to show {name} as current"), |snapshot| {
            let rows = snapshot.with_prefix(OUTLINE_ROW);
            (rows.iter().filter(|row| row.selected).map(|row| &row.label)).eq([name])
        })
    })
    .map(drop)
}

/// Opens the file at `path`, such as `alpha/src/main.rs`, with Find File.
fn open_with_finder(ui: &mut Ui<'_>, path: &str) -> Outcome {
    let (project, file) = path.split_once('/').expect("a project and a file");
    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, file, 2)?;
    let row = |snapshot: &UiSnapshot| {
        (snapshot.with_prefix("doc.row.").into_iter())
            .find(|row| (row.value.as_deref()).is_some_and(|value| value.contains(project)))
            .map(|row| row.id.clone())
    };
    let snapshot = ui.wait_for(path, |snapshot| row(snapshot).is_some())?;
    ui.click(&row(&snapshot).expect("the condition found it"))?;
    ui.press("ctrl-enter")?;
    let tab = tab(ui, path)?;
    ui.expect_selected(&tab, true)?;
    ui.expect_focused("doc.source")
}

/// The id of the open tab of the file at `path`.
fn tab(ui: &mut Ui<'_>, path: &str) -> Outcome<String> {
    let find = |snapshot: &UiSnapshot| {
        (snapshot.with_prefix("doc.tab.projects.source:").into_iter())
            .find(|tab| tab.id.ends_with(path))
            .map(|tab| tab.id.clone())
    };
    let snapshot = ui.wait_for(path, |snapshot| find(snapshot).is_some())?;
    Ok(find(&snapshot).expect("the condition found it"))
}

fn switch_to(ui: &mut Ui<'_>, path: &str) -> Outcome {
    let tab = tab(ui, path)?;
    ui.click(&tab)
}

/// Types at the caret of the active file, then takes the text back.
fn type_and_undo(ui: &mut Ui<'_>, path: &str) -> Outcome {
    ui.expect_focused("doc.source")?;
    let before = (ui.visible("doc.source")?.value).ok_or("the editor shows no text")?;
    ui.type_text("typed")?;
    ui.expect_text_contains("doc.source", "typed")?;
    let tab = tab(ui, path)?;
    ui.expect_selected(&tab, true)?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc.source", &before)
}

/// Opens the same file of both projects and returns to the first.
pub fn prepare_followed_tabs(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_selected(PROJECTS_TAB, true)?;
    open_with_finder(ui, CHANGED)?;
    expect_current(ui, PROJECTS, Some(CHANGED_ROW))?;
    open_with_finder(ui, CLEAN)?;
    expect_current(ui, PROJECTS, Some(CLEAN_ROW))?;
    switch_to(ui, CHANGED)?;
    expect_current(ui, PROJECTS, Some(CHANGED_ROW))
}

/// Clicks the tab of the second project's file and waits for its row.
pub fn switch_followed_tab(ui: &mut Ui<'_>) -> Outcome {
    switch_to(ui, CLEAN)?;
    expect_current(ui, PROJECTS, Some(CLEAN_ROW))
}

pub(super) fn follow_active_file(ui: &mut Ui<'_>) -> Outcome {
    let scope = ui.visible(RUN_SELECTOR)?.value;
    ui.expect_text(&format!("{PROJECTS}{LIBRARY_ROW}"), "collapsed")?;
    prepare_followed_tabs(ui)?;
    type_and_undo(ui, CHANGED)?;
    ui.checkpoint("closed-modules-revealed")?;

    // Outline has the symbol at the caret of the same file.
    go_to_position(ui, "4:5", "Ln 4, Col 5")?;
    expect_symbol(ui, "area")?;
    switch_followed_tab(ui)?;
    expect_symbol(ui, "Circle")?;
    ui.checkpoint("same-name-in-the-other-project")?;

    // The last of several quick clicks counts.
    for path in [CHANGED, CLEAN, CHANGED, CLEAN, CHANGED] {
        switch_to(ui, path)?;
    }
    expect_current(ui, PROJECTS, Some(CHANGED_ROW))?;
    expect_symbol(ui, "area")?;
    type_and_undo(ui, CHANGED)?;
    ui.checkpoint("after-quick-tab-changes")?;

    // Another view shows the file as soon as it is chosen.
    ui.click(FILES_TAB)?;
    expect_current(ui, FILES, Some("p1/files/file:src/shapes/circle.rs"))?;
    switch_to(ui, CLEAN)?;
    expect_current(ui, FILES, Some("p2/files/file:src/shapes/circle.rs"))?;
    ui.checkpoint("files-view")?;
    return_to_scrolled_views(ui)?;
    open_git_changes(ui)?;
    expect_current(ui, CHANGES, None)?;
    git::git_row(ui, ":file:src/shapes/circle.rs")?;
    ui.checkpoint("clean-file-in-changes")?;
    switch_to(ui, CHANGED)?;
    expect_current(ui, CHANGES, Some(":file:src/shapes/circle.rs"))?;
    type_and_undo(ui, CHANGED)?;
    ui.checkpoint("changed-file-in-changes")?;

    // A definition, Back and Forward.
    open_with_finder(ui, MAIN)?;
    expect_current(ui, CHANGES, None)?;
    reach_dock_tab(ui, "left", PROJECTS_TAB)?;
    expect_current(ui, PROJECTS, Some(MAIN_ROW))?;
    if ui.visible(RUN_SELECTOR)?.value != scope {
        return Err("following a file changed what Run applies to".into());
    }
    close_library(ui)?;
    switch_to(ui, MAIN)?;
    go_to_position(ui, "2:29", "Ln 2, Col 29")?;
    until_answered(
        ui,
        |ui| ui.press("f12"),
        |snapshot| (snapshot.text("doc.position")).is_some_and(|text| text.contains("Ln 3, Col 8")),
    )?;
    expect_current(ui, PROJECTS, Some(CHANGED_ROW))?;
    ui.checkpoint("definition-revealed")?;
    ui.press("alt-left")?;
    expect_current(ui, PROJECTS, Some(MAIN_ROW))?;
    ui.press("alt-right")?;
    expect_current(ui, PROJECTS, Some(CHANGED_ROW))?;

    // A module that the build configuration turns off.
    close_library(ui)?;
    open_with_finder(ui, INACTIVE)?;
    expect_current(ui, PROJECTS, Some(INACTIVE_ROW))?;
    ui.checkpoint("inactive-module-revealed")?;

    // A problem in a file whose branch is closed.
    open_with_finder(ui, PARENT)?;
    expect_current(ui, PROJECTS, Some(PARENT_ROW))?;
    ui.press("ctrl-end")?;
    ui.type_text("pub mod fresh;")?;
    ui.expect_text("doc.source", "pub mod fresh;")?;
    ui.click(PROBLEMS_TAB)?;
    let problem = row_where(ui, PROBLEM_ROW, |cells| {
        cells.starts_with("error\tunresolved module") && cells.contains("src/shapes/mod.rs:2:1")
    })?;
    switch_to(ui, MAIN)?;
    expect_current(ui, PROJECTS, Some(MAIN_ROW))?;
    close_library(ui)?;
    ui.click(&problem)?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 1")?;
    expect_current(ui, PROJECTS, Some(PARENT_ROW))?;
    ui.checkpoint("problem-revealed")?;

    // The quick fix for it. The user closes the library in the tree before
    // deciding. Cancel returns to the file; Apply goes to the created one.
    let create = |label: &str| label.starts_with("Create module at");
    let preview = |ui: &mut Ui<'_>, action: fn(&str) -> bool| {
        request_code_action(ui, true, action)?;
        pick_source_choice(ui, action)?;
        close_library(ui)
    };
    preview(ui, create)?;
    ui.click(EDIT_CANCEL)?;
    ui.expect_absent(EDIT_APPLY)?;
    let parent = tab(ui, PARENT)?;
    ui.expect_selected(&parent, true)?;
    expect_current(ui, PROJECTS, Some(PARENT_ROW))?;
    ui.checkpoint("cancelled-fix-revealed")?;
    preview(ui, create)?;
    ui.click(EDIT_APPLY)?;
    let created = tab(ui, CREATED)?;
    ui.expect_selected(&created, true)?;
    expect_current(ui, PROJECTS, Some(CREATED_ROW))?;
    type_and_undo(ui, CREATED)?;
    ui.checkpoint("created-module-revealed")?;
    choose(ui, "code", "undo-edit")?;
    ui.expect_absent(&created)?;
    expect_current(ui, PROJECTS, Some(PARENT_ROW))?;
    type_and_undo(ui, PARENT)?;

    // An edit without a new file returns to the edited one.
    switch_to(ui, CHANGED)?;
    go_to_position(ui, "1:12", "Ln 1, Col 12")?;
    preview(ui, |label| label.starts_with("Generate impl for"))?;
    ui.click(EDIT_APPLY)?;
    ui.expect_text_contains("status.message", "Applied `Generate impl")?;
    expect_current(ui, PROJECTS, Some(CHANGED_ROW))?;
    choose(ui, "code", "undo-edit")?;
    ui.expect_text_contains("status.message", "Undid the language edit")?;

    // Undo cannot remove a created file that changed on disk. Its tab stays.
    switch_to(ui, PARENT)?;
    go_to_position(ui, "2:10", "Ln 2, Col 10")?;
    preview(ui, create)?;
    ui.click(EDIT_APPLY)?;
    ui.expect_selected(&created, true)?;
    ui.expect_focused("doc.source")?;
    ui.change_file(CREATED, FileChange::Write("pub struct Elsewhere;\n"))?;
    choose(ui, "code", "undo-edit")?;
    ui.expect_text_contains("status.message", "Cannot undo the language edit")?;
    ui.expect_selected(&created, true)?;
    expect_current(ui, PROJECTS, Some(CREATED_ROW))?;
    ui.checkpoint("rejected-undo")
}

/// Scrolls the current file out of Files and out of Projects, and finds it in
/// view on returning to each of them.
fn return_to_scrolled_views(ui: &mut Ui<'_>) -> Outcome {
    // A low pane has room for only a few rows.
    let dock = ui.visible("dock.left")?.bounds;
    let edge = (dock.x + dock.width / 2., dock.y + dock.height);
    let raised = (edge.0, edge.1 - 280.);
    ui.drag(edge, raised)?;
    ui.expect_extent("dock.left", true, dock.height - 280.)?;
    let views = [
        (PROJECTS_TAB, PROJECTS, CLEAN_ROW),
        (FILES_TAB, FILES, "p2/files/file:src/shapes/circle.rs"),
    ];
    for (tab, tree, row) in views {
        reach_dock_tab(ui, "left", tab)?;
        expect_current(ui, tree, Some(row))?;
        let area = ui.visible("dock.left")?.bounds.center();
        ui.scroll_at(area, -30)?;
        ui.wait_for("the current row to leave the view", |snapshot| {
            let row = snapshot.find(&format!("{tree}{row}"));
            row.is_some_and(|row| row.visible.is_none())
        })?;
    }
    for (tab, tree, row) in views {
        reach_dock_tab(ui, "left", tab)?;
        expect_current(ui, tree, Some(row))?;
    }
    ui.checkpoint("returned-to-scrolled-view")?;
    ui.drag(raised, edge)?;
    ui.expect_extent("dock.left", true, dock.height).map(drop)
}

/// Closes the first project's library, under which its modules are.
fn close_library(ui: &mut Ui<'_>) -> Outcome {
    let row = format!("{PROJECTS}{LIBRARY_ROW}");
    reveal_project_item(ui, &row)?;
    ui.click(&format!("{row}.disclosure"))?;
    ui.expect_text(&row, "collapsed")
}
