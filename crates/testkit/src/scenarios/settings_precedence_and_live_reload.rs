//! Settings listed, edited in their files and applied without a restart.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "settings-precedence-and-live-reload",
    proves: "File > Settings… and its shortcut list every setting with value, source and description; the search field filters them; the buttons open the user and project files in the editor, whose saved edits apply at once with project over user over default and limit Find File; an invalid file is rejected with file, key and reason while the last valid value stays; a setting that needs a restart says so; the active project's file follows project switches",
    run: NativeRun::Fresh(settings_precedence_and_live_reload),
    checkpoints: &[
        "settings-listed",
        "settings-filtered",
        "user-value-applied",
        "project-value-applied",
        "find-file-limited",
        "invalid-file-rejected",
        "restart-pending",
        "active-project-followed",
        "final",
    ],
};

/// Element id of the Settings document tab.
const SETTINGS_TAB: &str = "doc.tab.workbench.settings:all";

/// The File Finder setting in the Settings document.
const RESULT_LIMIT: &str = "doc.setting.file-finder.result-limit";

/// The core setting that needs a restart, in the Settings document.
const RESTORE_DOCUMENTS: &str = "doc.setting.workbench.restore-documents";

/// Waits until the Settings document lists `id` with a value containing
/// `part`. The list draws only the settings that fit, so the search field
/// first narrows it to the setting's key.
fn expect_setting(ui: &mut Ui<'_>, id: &str, part: &str) -> Outcome {
    ui.expect_selected(SETTINGS_TAB, true)?;
    ui.click("doc.search")?;
    ui.press("ctrl-a")?;
    ui.type_text(id.strip_prefix("doc.setting.").unwrap_or(id))?;
    ui.expect_text_contains(id, part)
}

/// Opens a settings file from the Settings document with `button`, checks
/// the editor shows the file starting with `heading`, replaces its text by
/// typing `lines` and saves it.
fn edit_settings_file(ui: &mut Ui<'_>, button: &str, heading: &str, lines: &[&str]) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(button)?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "settings.toml" {
        return Err(format!("expected settings.toml to open, got {title:?}"));
    }
    ui.expect_trace(mark, &[("ui.activate", button)])?;
    ui.expect_text_contains("doc.source", heading)?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            ui.press("enter")?;
        }
        ui.type_text(line)?;
        // The editor reports the line that holds the cursor.
        ui.expect_text("doc.source", line)?;
    }
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")
}

fn settings_precedence_and_live_reload(ui: &mut Ui<'_>) -> Outcome {
    const ALPHA_SETTINGS: &str = "fixtures/finder-alpha/.retrowork/settings.toml";

    // The menu item opens the Settings document with every setting.
    let mark = ui.trace_mark()?;
    ui.click("menu.file")?;
    ui.click("menu.file.settings")?;
    ui.expect_selected(SETTINGS_TAB, true)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.file.settings"),
            ("command.executed", "workbench.show-settings"),
        ],
    )?;
    expect_setting(ui, RESULT_LIMIT, "200 (default)")?;
    expect_setting(
        ui,
        RESTORE_DOCUMENTS,
        "true (default) · Takes effect after a restart",
    )?;
    ui.expect_text_contains("doc.files", "config/settings.toml · Project file: none")?;
    ui.expect_present("doc.open-project")?;
    if !(ui.visible("doc.open-project")?.disabled_reason)
        .is_some_and(|reason| reason == "no project is open")
    {
        return Err("Open Project Settings File is available without a project".into());
    }
    ui.checkpoint("settings-listed")?;

    // The search field filters by key, description, value and source.
    ui.click("doc.search")?;
    ui.expect_focused("doc.search")?;
    ui.type_text("reopen")?;
    ui.expect_absent(RESULT_LIMIT)?;
    expect_setting(ui, RESTORE_DOCUMENTS, "true")?;
    ui.checkpoint("settings-filtered")?;
    ui.press("ctrl-a")?;
    ui.press("backspace")?;
    ui.expect_present("doc.setting.editor.font-family")?;

    // The user file opens with every setting described; saved edits apply.
    edit_settings_file(
        ui,
        "doc.open-user",
        "# RetroWork user settings.",
        &["[file-finder]", "result-limit = 5"],
    )?;
    ui.expect_output_contains("Settings applied from ")?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-p")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-alt-p"),
            ("command.executed", "workbench.show-settings"),
        ],
    )?;
    expect_setting(ui, RESULT_LIMIT, "5 (user file)")?;
    ui.checkpoint("user-value-applied")?;

    // A project's file overrides the user file.
    ui.press("ctrl-o")?;
    ui.choose_folder(Some("fixtures/finder-alpha"))?;
    ui.expect_text_contains("status.message", "Opened alpha")?;
    ui.click(SETTINGS_TAB)?;
    ui.expect_text_contains("doc.files", ALPHA_SETTINGS)?;
    edit_settings_file(
        ui,
        "doc.open-project",
        "# RetroWork project settings",
        &["[file-finder]", "result-limit = 1"],
    )?;
    ui.click(SETTINGS_TAB)?;
    expect_setting(ui, RESULT_LIMIT, "1 (project file)")?;
    ui.checkpoint("project-value-applied")?;

    // Find File applies the value without a restart.
    ui.press("ctrl-p")?;
    ui.wait_for("a finished file search", |snapshot| {
        snapshot
            .text("doc.summary")
            .is_some_and(|summary| summary.contains("files |"))
    })?;
    ui.expect_text_contains("doc.summary", "| first 1 shown")?;
    ui.expect_count("doc.row.", 1)?;
    ui.checkpoint("find-file-limited")?;

    // Another program writes invalid values: the whole file is rejected with
    // file, key and reason, and the last valid value stays in effect.
    ui.change_file(
        ALPHA_SETTINGS,
        FileChange::Replace("[file-finder]\nresult-limit = 0\ncolour = 1\n"),
    )?;
    ui.press("ctrl-alt-p")?;
    ui.expect_text_contains(
        "doc.problem.0",
        "finder-alpha/.retrowork/settings.toml: file-finder.colour: unknown setting",
    )?;
    ui.expect_text_contains(
        "doc.problem.1",
        "settings.toml: file-finder.result-limit: must be between 1 and 200",
    )?;
    expect_setting(ui, RESULT_LIMIT, "1 (project file)")?;
    ui.expect_output_contains("The last valid settings of ")?;
    ui.checkpoint("invalid-file-rejected")?;

    // A setting read only at start-up reports the value that waits for a restart.
    ui.change_file(
        crate::e2e::USER_SETTINGS,
        FileChange::Replace(
            "[file-finder]\nresult-limit = 5\n\n[workbench]\nrestore-documents = false\n",
        ),
    )?;
    expect_setting(
        ui,
        RESTORE_DOCUMENTS,
        "true (default) · Restart required: false applies after a restart",
    )?;
    ui.checkpoint("restart-pending")?;

    // The project settings follow the active project.
    ui.change_file(
        ALPHA_SETTINGS,
        FileChange::Replace("[file-finder]\nresult-limit = 2\n"),
    )?;
    expect_setting(ui, RESULT_LIMIT, "2 (project file)")?;
    ui.expect_absent("doc.problem.0")?;
    ui.press("ctrl-o")?;
    ui.choose_folder(Some("fixtures/finder-beta"))?;
    ui.expect_text_contains("status.message", "Opened beta")?;
    expect_setting(ui, RESULT_LIMIT, "5 (user file)")?;
    ui.expect_text_contains("doc.files", "finder-beta/.retrowork/settings.toml")?;
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("project"))?;
    expect_setting(ui, RESULT_LIMIT, "2 (project file)")?;
    ui.checkpoint("active-project-followed")
}
