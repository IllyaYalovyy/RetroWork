//! Exercises user shortcut changes through the workbench and source editor.

use super::{FileChange, HeadlessScenario, HeadlessStart, Outcome, Ui, selected_document};

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "keyboard-shortcuts",
    proves: "opens and searches Keyboard Shortcuts, edits the keymap, verifies contextual dispatch, warnings and menu hints, and retries after an unreadable replacement",
    crates: &["retrowork-editor"],
    start: HeadlessStart::Settings,
    steps: run,
};

const MENU: &str = "menu.tools.keyboard-shortcuts";
const TAB: &str = "doc.tab.workbench.shortcuts:all";
const ROW: &str = "doc.shortcut.workbench.show-shortcuts";
const SEARCH: &str = "doc.shortcut-search";
const OPEN: &str = "doc.open-keymap";
const FILE: &str = "config/keymap.toml";
const COMMAND: &str = "workbench.show-shortcuts";
const DEFAULT: &str = "ctrl-alt-shift-k";
const CUSTOM: &str = "ctrl-alt-shift-y";

/// Operates the default shortcut and checks that its own command received it.
pub fn open_by_shortcut(ui: &mut Ui<'_>) -> Outcome {
    press_shortcut(ui, DEFAULT)
}

fn press_shortcut(ui: &mut Ui<'_>, chord: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press(chord)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", &format!("key.{chord}")),
            ("command.executed", COMMAND),
        ],
    )?;
    ui.expect_selected(TAB, true)
}

pub(super) fn run(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("menu.tools")?;
    ui.expect_text(MENU, "Ctrl+Alt+Shift+K")?;
    ui.click(MENU)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", MENU), ("command.executed", COMMAND)],
    )?;
    ui.expect_selected(TAB, true)?;
    filter(ui, "keyboard shortcuts")?;
    ui.expect_text(
        ROW,
        "Workbench: Ctrl+Alt+Shift+K (Default) · Editor: Ctrl+Alt+Shift+K (Default)",
    )?;
    filter(ui, DEFAULT)?;
    ui.expect_present(ROW)?;
    ui.expect_absent("doc.shortcut.workbench.show-settings")?;
    ui.checkpoint("searched-defaults")?;
    open_by_shortcut(ui)?;

    let mark = ui.trace_mark()?;
    ui.click(OPEN)?;
    let (source, title) = selected_document(ui, "projects.source")?;
    if title != "keymap.toml" {
        return Err(format!("expected keymap.toml to open, got {title:?}"));
    }
    ui.expect_trace(mark, &[("ui.activate", OPEN)])?;
    ui.expect_text_contains("doc.source", "# RetroWork user keymap.")?;
    let lines = [
        r#"workbench."workbench.show-settings" = "ctrl-alt-shift-y""#,
        "this is malformed",
        r#"workbench."workbench.show-shortcuts" = "ctrl-alt-shift-y""#,
        r#"editor."workbench.show-shortcuts" = false"#,
    ];
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            ui.press("enter")?;
        }
        ui.type_text(line)?;
        ui.expect_text("doc.source", line)?;
    }
    ui.press("ctrl-s")?;
    ui.expect_file(FILE, &lines.join("\n"))?;
    ui.click(TAB)?;
    filter(ui, CUSTOM)?;
    ui.expect_text(
        ROW,
        "Workbench: Ctrl+Alt+Shift+Y (User) · Editor: Unbound (User)",
    )?;
    problem(ui, &["keymap.toml:2:"])?;
    problem(
        ui,
        &[
            "Shortcut conflict in Workbench",
            "workbench.show-settings",
            COMMAND,
        ],
    )?;
    ui.checkpoint("live-conflict")?;

    ui.click("menu.tools")?;
    ui.expect_text(MENU, "Ctrl+Alt+Shift+Y")?;
    ui.checkpoint("effective-menu")?;
    ui.press("escape")?;
    press_shortcut(ui, CUSTOM)?;
    no_shortcut(ui, DEFAULT)?;

    ui.click(&source)?;
    ui.click("doc.source")?;
    ui.expect_focused("doc.source")?;
    ui.click("menu.tools")?;
    ui.wait_for("the editor menu item without a binding", |snapshot| {
        snapshot.find(MENU).is_some_and(|node| node.value.is_none())
    })?;
    ui.press("escape")?;
    ui.expect_absent(MENU)?;
    ui.expect_focused("doc.source")?;
    no_shortcut(ui, DEFAULT)?;
    no_shortcut(ui, CUSTOM)?;

    // A failed read leaves the last map active. An atomic replacement
    // corrects it, and deleting the file restores both default scopes.
    ui.click(TAB)?;
    ui.change_file(FILE, FileChange::Replace(&"#".repeat(1024 * 1024 + 1)))?;
    problem(ui, &["keymap.toml", "is larger than 1024 KiB"])?;
    press_shortcut(ui, CUSTOM)?;
    ui.change_file(
        FILE,
        FileChange::Replace(r#"editor."workbench.show-shortcuts" = "ctrl-alt-shift-y""#),
    )?;
    ui.expect_text(
        ROW,
        "Workbench: Ctrl+Alt+Shift+K (Default) · Editor: Ctrl+Alt+Shift+Y (User)",
    )?;
    ui.click(&source)?;
    ui.click("doc.source")?;
    press_shortcut(ui, CUSTOM)?;
    ui.change_file(FILE, FileChange::Remove)?;
    filter(ui, DEFAULT)?;
    ui.expect_text(
        ROW,
        "Workbench: Ctrl+Alt+Shift+K (Default) · Editor: Ctrl+Alt+Shift+K (Default)",
    )?;
    open_by_shortcut(ui)
}

fn filter(ui: &mut Ui<'_>, query: &str) -> Outcome {
    ui.click(SEARCH)?;
    ui.expect_focused(SEARCH)?;
    ui.press("ctrl-a")?;
    ui.type_text(query)?;
    ui.expect_text(SEARCH, query)
}

fn no_shortcut(ui: &mut Ui<'_>, chord: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press(chord)?;
    ui.expect_trace(mark, &[("ui.key_down", chord)])?;
    ui.expect_no_trace(mark, "command.executed")
        .map_err(|error| format!("unbound {chord}: {error}"))
}

fn problem(ui: &mut Ui<'_>, parts: &[&str]) -> Outcome {
    ui.wait_for(
        &format!("keymap problem containing {parts:?}"),
        |snapshot| {
            snapshot
                .with_prefix("doc.keymap-problem.")
                .iter()
                .any(|row| {
                    row.visible.is_some() && parts.iter().all(|part| row.label.contains(part))
                })
        },
    )
    .map(drop)
}
