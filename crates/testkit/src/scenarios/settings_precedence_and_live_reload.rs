//! Settings found and changed in the application, and in their files.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "settings-precedence-and-live-reload",
    proves: "File > Settings… and its shortcut show every setting with a control, and the keyboard is in the field that finds them; a changed value is written into the user's settings file and applies at once, a refused one stays in its field with the reason, and Reset takes a value out of the file again; a value from the project's file comes first, is only shown and limits Find File; a file with mistakes is not applied and each mistake is named while the last valid value stays; the active project's file follows project switches",
    run: NativeRun::Fresh(settings_precedence_and_live_reload),
    checkpoints: &[
        "settings-listed",
        "value-changed",
        "theme-chosen",
        "cosmic-auto",
        "cosmic-ember",
        "project-value-shown",
        "invalid-file-named",
        "final",
    ],
};

/// Element id of the Settings document tab.
const SETTINGS_TAB: &str = "doc.tab.workbench.settings:all";

/// The field that finds settings.
const SEARCH: &str = "doc.field.search";

/// The setting that limits the files which Find File lists.
const RESULT_LIMIT: &str = "doc.field.file-finder.result-limit";

const THEME: &str = "doc.field.workbench.theme";

/// A setting that is read only at start-up.
const RESTORE_DOCUMENTS: &str = "doc.field.workbench.restore-documents";

/// Goes to the Settings document and shows only the settings with `words`.
fn find_setting(ui: &mut Ui<'_>, words: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-p")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-alt-p"),
            ("command.executed", "workbench.show-settings"),
        ],
    )?;
    ui.expect_selected(SETTINGS_TAB, true)?;
    // The field selects what is in it, so that new words take its place.
    ui.expect_focused(SEARCH)?;
    ui.type_text(words)?;
    ui.expect_text(SEARCH, words)
}

/// Choose the theme through View, checking that the menu handled the click.
pub fn choose_theme(ui: &mut Ui<'_>, id: &str) -> Outcome {
    ui.click("menu.view")?;
    ui.click("menu.view.theme")?;
    let mark = ui.trace_mark()?;
    ui.click(&format!("menu.view.theme.{id}"))?;
    ui.expect_absent("menu.view.theme")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.activate", "menu.view.theme"),
            ("command.executed", "workbench.choose-theme"),
        ],
    )
}

fn settings_precedence_and_live_reload(ui: &mut Ui<'_>) -> Outcome {
    const ALPHA_SETTINGS: &str = "fixtures/finder-alpha/.retrowork/settings.toml";
    let refused = format!("{RESULT_LIMIT}.problem");

    ui.click("menu.file")?;
    ui.click("menu.file.settings")?;
    ui.expect_selected(SETTINGS_TAB, true)?;
    ui.expect_focused(SEARCH)?;
    ui.expect_present("doc.node.editor")?;
    ui.expect_present("doc.button.open-user")?;
    ui.expect_absent("doc.button.open-project")?;
    ui.checkpoint("settings-listed")?;

    // The words can be in the name of a setting or in its explanation.
    ui.type_text("how many files")?;
    ui.expect_text(RESULT_LIMIT, "200")?;
    ui.expect_absent(RESTORE_DOCUMENTS)?;

    // A value that makes no sense stays in its field, and a good one is written
    // into the user's file, below the comments that a new file starts with.
    ui.click(RESULT_LIMIT)?;
    ui.press("ctrl-a")?;
    ui.type_text("0")?;
    ui.press("enter")?;
    ui.expect_text(&refused, "must be between 1 and 200")?;
    ui.press("ctrl-a")?;
    ui.type_text("5")?;
    ui.press("enter")?;
    ui.expect_absent(&refused)?;
    let written = "\n[file-finder]\nresult-limit = 5\n";
    ui.expect_file_with(
        crate::e2e::USER_SETTINGS,
        &format!("to end with {written:?}"),
        |text| text.ends_with(written),
    )?;
    ui.expect_tooltip(&format!("{RESULT_LIMIT}.reset"), "Reset to 200")?;
    ui.checkpoint("value-changed")?;

    // A choice and a switch apply at once. Reset takes a value back.
    find_setting(ui, "colours")?;
    ui.expect_absent(RESULT_LIMIT)?;
    ui.click(THEME)?;
    ui.click(&format!("{THEME}.1"))?;
    ui.expect_text(THEME, "Dark")?;
    ui.checkpoint("theme-chosen")?;
    choose_theme(ui, "cosmic-auto")?;
    ui.expect_text(THEME, "COSMIC Auto")?;
    ui.checkpoint("cosmic-auto")?;
    choose_theme(ui, "cosmic-ember-dark")?;
    ui.expect_text(THEME, "COSMIC Ember Dark")?;
    ui.checkpoint("cosmic-ember")?;
    ui.click(&format!("{THEME}.reset"))?;
    ui.expect_text(THEME, "Light")?;
    ui.expect_absent(&format!("{THEME}.reset"))?;
    find_setting(ui, "restore documents")?;
    ui.click(RESTORE_DOCUMENTS)?;
    ui.expect_text(RESTORE_DOCUMENTS, "off")?;

    // A project's file, opened from here, comes before the user's.
    ui.press("ctrl-o")?;
    ui.choose_folder(Some("fixtures/finder-alpha"))?;
    ui.expect_text_contains("status.message", "Opened alpha")?;
    find_setting(ui, "how many files")?;
    ui.expect_text(RESULT_LIMIT, "5")?;
    ui.click("doc.button.open-project")?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "settings.toml" {
        return Err(format!("expected settings.toml to open, got {title:?}"));
    }
    ui.expect_text_contains("doc.source", "# RetroWork project settings")?;
    ui.expect_focused("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("[file-finder]")?;
    ui.press("enter")?;
    ui.type_text("result-limit = 1")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    find_setting(ui, "how many files")?;
    ui.expect_text(RESULT_LIMIT, "1")?;
    ui.expect_absent(&format!("{RESULT_LIMIT}.reset"))?;
    ui.checkpoint("project-value-shown")?;
    ui.press("ctrl-p")?;
    ui.expect_text_contains("view.finder.files.summary", "first 1 shown")?;
    ui.press("escape")?;

    // Another program writes mistakes: none of the file is applied, each mistake
    // is named, and the last valid value stays.
    ui.change_file(
        ALPHA_SETTINGS,
        FileChange::Replace("[file-finder]\nresult-limit = 0\ncolour = 1\n"),
    )?;
    let problem = "doc.form.problem";
    ui.expect_text_contains(
        problem,
        "finder-alpha/.retrowork/settings.toml: file-finder.colour: unknown setting",
    )?;
    ui.expect_text_contains(
        problem,
        "settings.toml: file-finder.result-limit: must be between 1 and 200",
    )?;
    ui.expect_text(RESULT_LIMIT, "1")?;
    ui.checkpoint("invalid-file-named")?;
    ui.change_file(
        ALPHA_SETTINGS,
        FileChange::Replace("[file-finder]\nresult-limit = 2\n"),
    )?;
    ui.expect_text(RESULT_LIMIT, "2")?;
    ui.expect_absent(problem)?;

    // The project's values are those of the active project.
    ui.press("ctrl-o")?;
    ui.choose_folder(Some("fixtures/finder-beta"))?;
    ui.expect_text_contains("status.message", "Opened beta")?;
    ui.click(SETTINGS_TAB)?;
    ui.expect_text(RESULT_LIMIT, "5")?;
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("project"))?;
    ui.click(SETTINGS_TAB)?;
    ui.expect_text(RESULT_LIMIT, "2")
}
