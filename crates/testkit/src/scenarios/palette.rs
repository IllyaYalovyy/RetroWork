//! The command palette, opened, filtered and run by keyboard and pointer.

use super::*;

/// Element id of the palette's search field.
pub const PALETTE_QUERY: &str = "palette.query";

/// Element id of the palette's count of matching commands.
const PALETTE_COUNT: &str = "palette.count";

/// Element id of View > Command Palette….
const PALETTE_MENU_ITEM: &str = "menu.view.command-palette";

/// Element id of the palette entry `id`.
pub(super) fn palette_item(id: &str) -> String {
    format!("palette.item.{id}")
}

/// The ids of the palette entries drawn and visible, from the top.
fn palette_rows(snapshot: &UiSnapshot) -> Vec<String> {
    let mut rows: Vec<_> = (snapshot.with_prefix("palette.item.").into_iter())
        .filter(|row| row.visible.is_some())
        .collect();
    rows.sort_by(|a, b| a.bounds.y.total_cmp(&b.bounds.y));
    rows.into_iter().map(|row| row.id.clone()).collect()
}

/// Opens the palette with Ctrl+Shift+P and types `query`.
pub(super) fn search_palette(ui: &mut Ui<'_>, query: &str) -> Outcome {
    ui.press("ctrl-shift-p")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.type_text(query)?;
    ui.expect_text(PALETTE_QUERY, query)
}

/// Waits until the highlighted first match is entry `id`, shown as `path`
/// with the shortcut `chord`, empty for none.
pub(super) fn expect_first_match(ui: &mut Ui<'_>, id: &str, path: &str, chord: &str) -> Outcome {
    let item = palette_item(id);
    ui.wait_for(
        &format!("{item} highlighted first as {path:?} with {chord:?}"),
        |snapshot| {
            palette_rows(snapshot).first() == Some(&item)
                && snapshot.find(&item).is_some_and(|row| {
                    row.selected && row.label == path && row.value.as_deref() == Some(chord)
                })
        },
    )
    .map(drop)
}

/// Waits until the palette has closed and checks that `part` has the
/// keyboard again.
fn expect_palette_closed(ui: &mut Ui<'_>, part: &str) -> Outcome {
    ui.expect_absent(PALETTE_QUERY)?;
    ui.expect_focused(part)
}

/// Runs the highlighted entry `id` with Enter and checks that it ran
/// `command` and that the editor has the keyboard.
fn enter_in_palette(ui: &mut Ui<'_>, id: &str, command: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", &palette_item(id)),
            ("dialog.closed", "palette"),
            ("command.executed", command),
        ],
    )?;
    expect_palette_closed(ui, "doc.source")
}

/// Closes the palette with Escape and checks that nothing ran and `part` has
/// the keyboard.
fn escape_palette(ui: &mut Ui<'_>, part: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("escape")?;
    expect_palette_closed(ui, part)?;
    ui.expect_no_trace(mark, "command.executed")
}

/// Runs the palette workflow in the active editable source, whose text it
/// replaces.
pub fn run_commands_from_the_palette(ui: &mut Ui<'_>) -> Outcome {
    prepare_line_source(ui)?;
    ui.press("ctrl-home")?;
    list_filter_and_run(ui)?;
    close_without_running(ui)?;
    refuse_unavailable_command(ui)?;
    run_on_the_selection(ui)?;
    pick_palette_rows(ui)?;
    focus_requested_by_a_command(ui)?;
    search_without_a_match(ui)
}

/// Opens the palette by shortcut, filters it by a fuzzy query and runs the
/// match with Enter in the editor.
fn list_filter_and_run(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-p")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-shift-p"),
            ("dialog.opened", "palette"),
        ],
    )?;
    ui.wait_for("every command listed", |snapshot| {
        (snapshot.text(PALETTE_COUNT))
            .and_then(|text| text.strip_suffix(" commands")?.split_once(" of "))
            .is_some_and(|(shown, total)| shown == total && total != "0")
    })?;
    ui.checkpoint("all-commands")?;
    ui.type_text("tgcm")?;
    expect_first_match(
        ui,
        "editor.toggle-comment",
        "Edit › Toggle Comment",
        "Ctrl+Shift+C",
    )?;
    ui.checkpoint("fuzzy-filtered")?;
    enter_in_palette(ui, "editor.toggle-comment", "editor.toggle-comment")?;
    expect_line(ui, 1, "// alpha")?;
    ui.checkpoint("ran-in-the-editor")
}

/// Escape closes the palette opened by shortcut, by menu and from the find
/// field, and gives the keyboard back each time.
fn close_without_running(ui: &mut Ui<'_>) -> Outcome {
    search_palette(ui, "toggle")?;
    escape_palette(ui, "doc.source")?;
    expect_line(ui, 1, "// alpha")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.view")?;
    ui.click(PALETTE_MENU_ITEM)?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", PALETTE_MENU_ITEM),
            ("command.executed", "workbench.command-palette"),
            ("dialog.opened", "palette"),
        ],
    )?;
    ui.checkpoint("opened-by-menu")?;
    // The menu took the keyboard from the editor; it goes back there.
    escape_palette(ui, "doc.source")?;
    ui.press("end")?;
    ui.type_text("!")?;
    ui.expect_text("doc.source", "// alpha!")?;

    ui.press("ctrl-f")?;
    ui.expect_focused("doc.find.query")?;
    search_palette(ui, "dock")?;
    escape_palette(ui, "doc.find.query")?;
    ui.press("escape")?;
    ui.expect_focused("doc.source")?;

    // The shortcut also replaces an open context menu.
    ui.press("shift-f10")?;
    ui.expect_present("context.editor")?;
    search_palette(ui, "dock")?;
    ui.expect_absent("context.editor")?;
    escape_palette(ui, "doc.source")
}

/// Copy without selected text is listed with its reason, and neither Enter
/// nor a click runs it.
fn refuse_unavailable_command(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-home")?;
    search_palette(ui, "copy")?;
    let copy = palette_item("editor.copy");
    expect_first_match(ui, "editor.copy", "Editor context menu › Copy", "")?;
    let reason = ui.visible(&copy)?.disabled_reason;
    if reason.as_deref() != Some("Select the text to cut or copy first") {
        return Err(format!("`{copy}` is disabled with {reason:?}"));
    }
    ui.checkpoint("unavailable-command")?;
    for by_pointer in [false, true] {
        let mark = ui.trace_mark()?;
        if by_pointer {
            ui.click(&copy)?;
        } else {
            ui.press("enter")?;
        }
        ui.expect_trace(mark, &[("palette.refused", &copy)])?;
        ui.expect_no_trace(mark, "command.executed")?;
        ui.expect_focused(PALETTE_QUERY)?;
    }
    ui.expect_text_contains("status.message", "Copy cannot run: Select the text")?;
    escape_palette(ui, "doc.source")?;
    refuse_commands_without_their_tab(ui)
}

/// Checks matching disabled reasons in the menu and palette while a source is active.
fn refuse_commands_without_their_tab(ui: &mut Ui<'_>) -> Outcome {
    const NO_LOG: &str = "no log is open; select one in Sources first";
    const NO_FINDER: &str = "Switch to Find File first";
    for (menu, item, command, query, path, chord, reason) in [
        (
            "filters",
            "clear",
            "logs.filter.clear",
            "clear filter",
            "Filters › Clear Filter",
            "Ctrl+Alt+F",
            NO_LOG,
        ),
        (
            "view",
            "reload-log",
            "logs.reload",
            "reload log",
            "View › Reload Log",
            "F5",
            NO_LOG,
        ),
        (
            "tools",
            "open-selected-file",
            "finder.open",
            "open selected file",
            "Tools › Open Selected File",
            "Ctrl+Enter",
            NO_FINDER,
        ),
        (
            "tools",
            "next-result",
            "finder.next",
            "next result",
            "Tools › Next Result",
            "Alt+Down",
            NO_FINDER,
        ),
    ] {
        let row = format!("menu.{menu}.{item}");
        ui.click(&format!("menu.{menu}"))?;
        expect_disabled_reason(ui, &row, reason)?;
        if command == "finder.next" {
            ui.checkpoint("unavailable-finder-menu")?;
        }
        ui.press("escape")?;
        ui.expect_absent(&row)?;
        ui.click("doc.source")?;
        ui.expect_focused("doc.source")?;
        search_palette(ui, query)?;
        expect_first_match(ui, command, path, chord)?;
        let entry = palette_item(command);
        expect_disabled_reason(ui, &entry, reason)?;
        if command == "logs.filter.clear" {
            ui.checkpoint("log-command-refused")?;
        }
        let mark = ui.trace_mark()?;
        ui.press("enter")?;
        ui.expect_trace(mark, &[("palette.refused", &entry)])?;
        ui.expect_no_trace(mark, "command.executed")?;
        ui.expect_focused(PALETTE_QUERY)?;
        ui.expect_text_contains("status.message", &format!("cannot run: {reason}"))?;
        escape_palette(ui, "doc.source")?;
    }
    Ok(())
}

fn expect_disabled_reason(ui: &mut Ui<'_>, id: &str, reason: &str) -> Outcome {
    let shown = ui.visible(id)?.disabled_reason;
    if shown.as_deref() == Some(reason) {
        Ok(())
    } else {
        Err(format!(
            "`{id}` has disabled reason {shown:?}, expected {reason:?}"
        ))
    }
}

/// Copy and Paste act on the selection and cursor the editor had before the
/// palette opened.
fn run_on_the_selection(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-home")?;
    ui.press("shift-end")?;
    ui.expect_text("doc.selection", "// alpha!")?;
    search_palette(ui, "copy")?;
    expect_first_match(ui, "editor.copy", "Editor context menu › Copy", "")?;
    enter_in_palette(ui, "editor.copy", "editor.copy")?;
    ui.expect_text("doc.selection", "// alpha!")?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    expect_line(ui, 2, "beta")?;
    search_palette(ui, "paste")?;
    enter_in_palette(ui, "editor.paste", "editor.paste")?;
    expect_line(ui, 2, "// alpha!beta")?;
    ui.checkpoint("pasted-at-the-cursor")
}

/// Moves the highlight with the arrow keys, runs a row by pointer, and runs
/// a command that is not about the editor.
pub fn pick_palette_rows(ui: &mut Ui<'_>) -> Outcome {
    search_palette(ui, "line")?;
    let rows = palette_rows(&ui.wait_for("several matches of line", |snapshot| {
        let rows = palette_rows(snapshot);
        rows.len() > 2 && snapshot.find(&rows[0]).is_some_and(|row| row.selected)
    })?);
    ui.press("down")?;
    ui.expect_selected(&rows[1], true)?;
    ui.expect_selected(&rows[0], false)?;
    ui.press("up")?;
    ui.expect_selected(&rows[0], true)?;
    let duplicate = palette_item("editor.duplicate-line");
    let mark = ui.trace_mark()?;
    ui.click(&duplicate)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", &duplicate),
            ("command.executed", "editor.duplicate-line"),
        ],
    )?;
    expect_palette_closed(ui, "doc.source")?;
    ui.press("ctrl-end")?;
    ui.press("ctrl-home")?;
    ui.press("ctrl-a")?;
    ui.expect_text_contains("doc.selection", "beta\n")?;
    let lines = ui.visible("doc.selection")?.value.unwrap_or_default();
    if lines.lines().count() != 5 {
        return Err(format!("`doc.selection` has no duplicated line: {lines:?}"));
    }
    ui.press("ctrl-home")?;

    search_palette(ui, "bottom dock")?;
    expect_first_match(
        ui,
        "view.toggle-bottom-dock",
        "View › Bottom Dock",
        "Ctrl+J",
    )?;
    enter_in_palette(ui, "view.toggle-bottom-dock", "view.toggle-bottom-dock")?;
    ui.expect_absent("dock.bottom")?;
    search_palette(ui, "bottom dock")?;
    ui.click(&palette_item("view.toggle-bottom-dock"))?;
    ui.expect_present("dock.bottom")?;
    expect_palette_closed(ui, "doc.source")
}

/// Go to Line run from the palette opens its bar, which keeps the keyboard.
fn focus_requested_by_a_command(ui: &mut Ui<'_>) -> Outcome {
    search_palette(ui, "go to line")?;
    expect_first_match(ui, "editor.go-to-line", "Edit › Go to Line", "Ctrl+G")?;
    ui.press("enter")?;
    expect_palette_closed(ui, "doc.goto.line")?;
    ui.checkpoint("command-took-the-focus")?;
    ui.press("escape")?;
    ui.expect_focused("doc.source")
}

/// A query typed after a click in the search field that matches nothing
/// says so; a click outside the palette closes it.
fn search_without_a_match(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-shift-p")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.click(PALETTE_QUERY)?;
    ui.type_text("qqqq")?;
    ui.expect_present("palette.empty")?;
    ui.expect_text_contains(PALETTE_COUNT, "0 of ")?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.checkpoint("no-match")?;
    let (_, height) = ui.window_size()?;
    let mark = ui.trace_mark()?;
    ui.click_at(20., height - 40.)?;
    expect_palette_closed(ui, "doc.source")?;
    ui.expect_trace(mark, &[("dialog.closed", "palette")])?;
    ui.expect_no_trace(mark, "command.executed")
}
