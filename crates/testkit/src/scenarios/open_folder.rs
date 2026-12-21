//! File > Open Folder opens every kind of folder through one command.

use super::*;

/// Opens fresh, configured, repeated and unusable folders.
pub const OPEN_FOLDER: &str = "open-folder";
/// Drops the click on File > Open Folder.
pub const DROPPED_OPEN_FOLDER: &str = "dropped-pointer-choosing-open-folder";
/// Lands that click on the menu item below.
pub const MISAIMED_OPEN_FOLDER: &str = "misaimed-pointer-choosing-open-folder";

const MENU_ITEM: &str = "menu.file.open-folder";
const PALETTE_ITEM: &str = "palette.item.projects.open";
const PLAIN: &str = "fixtures/import-folder";
const NINJA: &str = "fixtures/ninja";
const UNUSABLE: &str = "fixtures/finder-beta";
const CONFIG: &str = ".retrowork/project.toml";

/// Opens the File menu, so that only the choice in it is left.
pub fn prepare_open_folder(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.file")?;
    ui.visible(MENU_ITEM).map(drop)
}

/// Chooses Open Folder in the open File menu and waits for the system picker.
pub fn choose_open_folder(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(MENU_ITEM)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", MENU_ITEM), ("dialog.opened", "folder")],
    )
}

/// Replaces the configuration of the open project in `folder` with an invalid
/// one, returns to the project twice, and repairs the file. The project must
/// come forward each time, with an explanation until the file is valid.
pub(super) fn return_to_invalid_configuration(
    ui: &mut Ui<'_>,
    folder: &str,
    selected: &str,
) -> Outcome {
    let config = format!("{folder}/{CONFIG}");
    let valid = ui.read_file(&config)?;
    let invalid = valid.replace("version = 1", "version = 9");
    ui.change_file(&config, FileChange::Write(&invalid))?;
    let reason = "unsupported project configuration version 9";
    for _ in 0..2 {
        expect_unusable_configuration(ui, folder, selected, reason)?;
    }
    ui.expect_file(&config, &invalid)?;
    ui.checkpoint("open-project-invalid-metadata")?;
    ui.change_file(&config, FileChange::Write(&valid))?;
    expect_usable_configuration(ui, folder, selected)?;
    ui.expect_file(&config, &valid)
}

/// Chooses the folder of an open project whose configuration is unusable for
/// `reason`.
fn expect_unusable_configuration(
    ui: &mut Ui<'_>,
    folder: &str,
    selected: &str,
    reason: &str,
) -> Outcome {
    let mark = ui.trace_mark()?;
    request_open_folder(ui)?;
    ui.choose_folder(Some(folder))?;
    ui.expect_trace(mark, &[("configuration.invalid", reason)])?;
    let path = format!("/{folder}:");
    for part in [
        "Cannot use the configuration of ",
        reason,
        "use File > Open Folder again",
    ] {
        ui.expect_text_contains("status.message", part)?;
        ui.expect_output_contains(part)?;
    }
    ui.expect_tooltip("status.message", &path)?;
    ui.expect_output_contains(&path)?;
    expect_focused_without_discovery(ui, mark, selected)
}

/// Chooses the folder of an open project whose configuration is valid again.
fn expect_usable_configuration(ui: &mut Ui<'_>, folder: &str, selected: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    request_open_folder(ui)?;
    ui.choose_folder(Some(folder))?;
    ui.expect_text("status.message", "Project is already open")?;
    ui.expect_no_trace(mark, "configuration.invalid")?;
    expect_focused_without_discovery(ui, mark, selected)
}

fn expect_focused_without_discovery(ui: &mut Ui<'_>, mark: u64, selected: &str) -> Outcome {
    ui.expect_selected(selected, true)?;
    ui.expect_no_trace(mark, "project.opened")?;
    ui.expect_no_trace(mark, "project.failed")?;
    ui.expect_count("view.projects.tree.node.discovery-", 0)
        .map(drop)
}

/// The only way to open a folder is Open Folder, whatever the folder holds.
pub fn open_folder(ui: &mut Ui<'_>) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    ui.expect_text(
        "view.projects.tree.empty",
        "Use File > Open Folder to start.",
    )?;
    ui.press("ctrl-shift-p")?;
    ui.type_text("Import Project")?;
    ui.expect_count("palette.item.", 0)?;
    ui.press("ctrl-a")?;
    ui.type_text("Open Folder")?;
    ui.visible(PALETTE_ITEM)?;
    ui.checkpoint("palette")?;
    let mark = ui.trace_mark()?;
    ui.click(PALETTE_ITEM)?;
    ui.choose_folder(None)?;
    ui.expect_trace(mark, &[("dialog.closed", "folder")])?;
    ui.expect_no_trace(mark, "project.discovering")?;

    prepare_open_folder(ui)?;
    ui.expect_absent("menu.file.import-project")?;
    ui.checkpoint("file-menu")?;
    choose_open_folder(ui)?;
    ui.choose_folder(Some(PLAIN))?;
    ui.expect_text("status.message", "Opened import-folder (0 units, Files)")?;
    ui.expect_present(&project_node("group:Sources"))?;
    let plain = format!("{PLAIN}/{CONFIG}");
    let created = ui.read_file(&plain)?;
    if !created.contains("provider = \"projects.files\"") {
        return Err(format!("{plain} holds {created:?}"));
    }
    ui.checkpoint("fresh-plain-folder")?;

    // The team's own file, with a comment, replaces the one just created.
    let shared = format!("# Kept by the team.\n{created}");
    ui.change_file(&plain, FileChange::Write(&shared))?;
    let configured = format!("{NINJA}/{CONFIG}");
    let manifest = format!("{NINJA}/build.ninja");
    let rules = ui.read_file(&manifest)?;
    ui.change_file(
        &format!("{NINJA}/.retrowork"),
        FileChange::Rename(&format!("{NINJA}/fixture-configuration")),
    )?;
    open_project(ui, "ninja", "ninja")?;
    ui.expect_present("view.projects.tree.node.p2/unit:build")?;
    let created = ui.read_file(&configured)?;
    if !created.contains("provider = \"ninja\"") {
        return Err(format!("{configured} holds {created:?}"));
    }
    ui.expect_file(&manifest, &rules)?;
    ui.checkpoint("fresh-ninja-folder")?;

    let mark = ui.trace_mark()?;
    request_open_folder(ui)?;
    ui.choose_folder(Some(PLAIN))?;
    ui.expect_text("status.message", "Project is already open")?;
    ui.expect_selected(&project_node("project"), true)?;
    ui.expect_absent("view.projects.tree.node.p3/project")?;
    ui.expect_no_trace(mark, "project.opened")?;
    ui.expect_file(&plain, &shared)?;
    ui.checkpoint("already-open")?;

    return_to_invalid_configuration(ui, PLAIN, &project_node("project"))?;

    // A directory in place of the file cannot be read as one.
    let unit = "view.projects.tree.node.p2/unit:build";
    ui.click(unit)?;
    ui.expect_selected(unit, true)?;
    let saved = format!("{NINJA}/saved.toml");
    let directory = format!("{NINJA}/fixture-configuration");
    ui.change_file(&configured, FileChange::Rename(&saved))?;
    ui.change_file(&directory, FileChange::Rename(&configured))?;
    ui.click(&project_node("project"))?;
    for _ in 0..2 {
        expect_unusable_configuration(ui, NINJA, unit, "cannot read")?;
    }
    ui.checkpoint("open-project-unreadable-metadata")?;
    ui.change_file(&configured, FileChange::Rename(&directory))?;
    ui.change_file(&saved, FileChange::Rename(&configured))?;
    expect_usable_configuration(ui, NINJA, unit)?;
    ui.expect_file(&configured, &created)?;
    ui.expect_file(&manifest, &rules)?;

    let unusable = format!("{UNUSABLE}/{CONFIG}");
    let valid = ui.read_file(&unusable)?;
    let invalid = valid.replace("version = 1", "version = 9");
    ui.change_file(&unusable, FileChange::Write(&invalid))?;
    request_open_folder(ui)?;
    ui.choose_folder(Some(UNUSABLE))?;
    let reason = "unsupported project configuration version 9";
    ui.expect_text_contains("status.message", reason)?;
    ui.expect_output_contains("/fixtures/finder-beta:")?;
    ui.expect_output_contains(reason)?;
    ui.expect_output_contains("choose Retry Discovery in Project Health")?;
    ui.checkpoint("invalid-metadata")?;
    let failure = ui
        .expect_count("view.projects.tree.node.discovery-", 1)?
        .with_prefix("view.projects.tree.node.discovery-")[0]
        .id
        .clone();
    ui.double_click(&failure)?;
    let discovery = health_entry(ui, "Discovery", reason)?;
    ui.expect_file(&unusable, &invalid)?;
    ui.checkpoint("retry-offered")?;

    ui.change_file(&unusable, FileChange::Write(&valid))?;
    ui.double_click(&format!("{discovery}/action"))?;
    ui.expect_text_contains("status.message", "Opened beta (")?;
    ui.expect_absent(&failure)?;
    ui.expect_file(&unusable, &valid)?;
    ui.checkpoint("metadata-repaired")
}
