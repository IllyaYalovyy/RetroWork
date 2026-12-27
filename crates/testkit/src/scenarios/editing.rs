//! Steps that edit a source: find and replace, go to line, line commands,
//! gutter marks, bracket pairs, indentation and the editor's context menus.

use super::*;

/// The text the find scenario searches: three lines with `red` in seven places.
const FIND_LINES: [&str; 3] = ["red green red", "Red RED redo", "green red_x red"];

/// Replaces the active source's text with `lines`, one per line.
fn type_lines(ui: &mut Ui<'_>, lines: &[&str]) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            ui.press("enter")?;
        }
        ui.type_text(line)?;
    }
    ui.expect_text("doc.save-state", "Modified")
}

/// Saves a known source and opens Find from the Edit menu.
fn open_find_with_sample_text(ui: &mut Ui<'_>) -> Outcome {
    type_lines(ui, &FIND_LINES)?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;

    ui.click("menu.edit")?;
    ui.click("menu.edit.find")?;
    ui.expect_focused("doc.find.query")?;
    ui.expect_absent("doc.find.replacement")
}

/// Types the query and checks that the first of seven matches is current.
fn find_red(ui: &mut Ui<'_>) -> Outcome {
    ui.type_text("red")?;
    ui.expect_text("doc.find.count", "1/7")
}

/// With the find bar showing seven matches of `red` and the first current,
/// steps through them with Enter, Shift+Enter and the buttons.
pub fn step_through_matches(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text("doc.selection", "red")?;
    ui.press("enter")?;
    ui.expect_text("doc.find.count", "2/7")?;
    ui.press("shift-enter")?;
    ui.expect_text("doc.find.count", "1/7")?;
    ui.click("doc.find.next")?;
    ui.expect_text("doc.find.count", "2/7")?;
    ui.click("doc.find.previous")?;
    ui.expect_text("doc.find.count", "1/7")
}

/// Replaces the text of the find field, which must have the keyboard.
pub(super) fn type_query(ui: &mut Ui<'_>, query: &str) -> Outcome {
    ui.press("ctrl-a")?;
    ui.type_text(query)
}

/// Moves the cursor with Ctrl+G and checks the status line names `place`.
pub(super) fn go_to(ui: &mut Ui<'_>, typed: &str, place: &str, line: &str) -> Outcome {
    go_to_position(ui, typed, place)?;
    ui.expect_text("doc.source", line)
}

pub(super) fn go_to_position(ui: &mut Ui<'_>, typed: &str, place: &str) -> Outcome {
    ui.press("ctrl-g")?;
    ui.expect_focused("doc.goto.line")?;
    type_query(ui, typed)?;
    ui.press("enter")?;
    ui.expect_absent("doc.goto.line")?;
    ui.expect_text_contains("doc.position", place)
}

/// Runs the find, replace and go-to-line workflow in the active editable
/// source, whose text it replaces and saves.
pub fn find_and_replace_in_active_source(ui: &mut Ui<'_>) -> Outcome {
    open_find_with_sample_text(ui)?;
    find_red(ui)?;
    step_through_matches(ui)?;
    ui.checkpoint("found-text")?;
    ui.press("escape")?;
    ui.expect_absent("doc.find.query")?;
    ui.expect_focused("doc.source")?;
    ui.press("ctrl-f")?;
    ui.expect_focused("doc.find.query")?;
    ui.expect_text("doc.find.query", "red")?;

    // Case, whole word and regular expression change what matches.
    ui.click("doc.find.case")?;
    ui.expect_selected("doc.find.case", true)?;
    ui.expect_text("doc.find.count", "1/5")?;
    ui.click("doc.find.word")?;
    ui.expect_selected("doc.find.word", true)?;
    ui.expect_text("doc.find.count", "1/3")?;
    ui.click("doc.find.next")?;
    ui.expect_text("doc.find.count", "2/3")?;
    ui.expect_text("doc.selection", "red")?;
    ui.click("doc.find.word")?;
    ui.click("doc.find.regex")?;
    ui.expect_selected("doc.find.regex", true)?;
    ui.click("doc.find.query")?;
    type_query(ui, "gr(e+)n")?;
    ui.expect_text("doc.find.count", "2/2")?;
    ui.expect_text("doc.selection", "green")?;
    ui.checkpoint("regular-expression-found")?;
    type_query(ui, "(open")?;
    ui.expect_text_contains("doc.find.message", "Invalid regular expression")?;
    ui.expect_text("doc.find.count", "")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("invalid-expression-reported")?;

    // Edit > Replace and Replace All edit the document.
    ui.press("escape")?;
    ui.press("ctrl-home")?;
    ui.click("menu.edit")?;
    ui.click("menu.edit.replace")?;
    ui.expect_present("doc.find.replacement")?;
    ui.click("doc.find.regex")?;
    ui.click("doc.find.case")?;
    ui.click("doc.find.query")?;
    type_query(ui, "red")?;
    ui.expect_text("doc.find.count", "1/7")?;
    ui.click("doc.find.replacement")?;
    ui.type_text("X")?;
    ui.click("doc.find.replace")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_text("doc.find.message", "Replaced 1 match")?;
    ui.expect_text_contains("doc.find.count", "/6")?;
    ui.click("doc.find.replace-all")?;
    ui.expect_text("doc.find.message", "Replaced 6 matches")?;
    ui.expect_text("doc.find.count", "No matches")?;
    ui.checkpoint("replaced-all")?;
    go_to(ui, "1:1", "Ln 1, Col 1", "X green X")?;
    go_to(ui, "2", "Ln 2, Col 1", "X X Xo")?;
    go_to(ui, "3:3", "Ln 3, Col 3", "green X_x X")?;
    ui.expect_text("doc.save-state", "Modified")?;

    // Replace All is one undo step, and Replace another.
    ui.press("ctrl-z")?;
    go_to(ui, "3", "Ln 3, Col 1", "green red_x red")?;
    go_to(ui, "1", "Ln 1, Col 1", "X green red")?;
    ui.press("ctrl-z")?;
    go_to(ui, "1", "Ln 1, Col 1", "red green red")?;
    ui.expect_text("doc.save-state", "Saved")?;

    // Go > Go to Line explains what it cannot read.
    ui.click("menu.go")?;
    ui.click("menu.go.go-to-line")?;
    ui.expect_focused("doc.goto.line")?;
    ui.type_text("two")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.goto.message", "Enter a line number")?;
    ui.checkpoint("go-to-line-refused")?;
    ui.click("doc.goto.line")?;
    type_query(ui, "3:7")?;
    ui.click("doc.goto.go")?;
    ui.expect_absent("doc.goto.line")?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 7")?;
    // Behind the last line is the last line.
    ui.press("ctrl-g")?;
    ui.expect_focused("doc.goto.line")?;
    type_query(ui, "99")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 1")?;
    ui.press("ctrl-g")?;
    ui.expect_focused("doc.goto.line")?;
    ui.click("doc.goto.close")?;
    ui.expect_absent("doc.goto.line")?;
    ui.click("doc.source")?;
    ui.press("ctrl-h")?;
    ui.expect_present("doc.find.replacement")?;
    ui.click("doc.find.close")?;
    ui.expect_absent("doc.find.query")
}

/// The text the line commands start from.
const LINE_TEXT: [&str; 4] = ["alpha", "beta", "gamma", "delta"];

/// Replaces the active source's text with four short lines.
pub fn prepare_line_source(ui: &mut Ui<'_>) -> Outcome {
    type_lines(ui, &LINE_TEXT)
}

/// Sets up a known buffer through real input before the gutter is exercised.
pub fn prepare_gutter_marks(ui: &mut Ui<'_>) -> Outcome {
    prepare_line_source(ui)?;
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    ui.expect_selected("doc.gutter.2", false)
}

/// Clicks the second line's mark strip and waits for the routed event.
pub fn toggle_gutter_mark(ui: &mut Ui<'_>, selected: bool) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("doc.gutter.2")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("gutter.clicked", "line 2 revision "),
        ],
    )?;
    ui.expect_selected("doc.gutter.2", selected)
}

/// Runs the same gutter input and keyboard workflow in both kinds of window.
pub fn exercise_gutter_marks(ui: &mut Ui<'_>) -> Outcome {
    toggle_gutter_mark(ui, true)?;
    ui.expect_text_contains("doc.gutter.2", "sample.gutter · bookmark · Bookmark")?;
    ui.expect_focused("doc.source")?;
    expect_line(ui, 1, "alpha")?;
    ui.checkpoint("marked")?;

    ui.press("enter")?;
    ui.expect_selected("doc.gutter.2", false)?;
    ui.expect_selected("doc.gutter.3", true)?;
    ui.checkpoint("moved-after-edit")?;

    ui.press("ctrl-z")?;
    ui.expect_selected("doc.gutter.2", true)?;
    ui.expect_selected("doc.gutter.3", false)?;
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    toggle_gutter_mark(ui, false)?;
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    ui.checkpoint("cleared-after-undo")
}

/// Chooses an item of the Edit menu with the pointer.
fn choose_edit(ui: &mut Ui<'_>, item: &str) -> Outcome {
    ui.click("menu.edit")?;
    ui.click(&format!("menu.edit.{item}"))?;
    ui.expect_absent(&format!("menu.edit.{item}"))?;
    ui.expect_focused("doc.source")
}

/// Chooses an item of the menu Lines, which opens from the Edit menu.
fn choose_lines(ui: &mut Ui<'_>, item: &str) -> Outcome {
    ui.click("menu.edit")?;
    ui.point_at("menu.lines")?;
    ui.click(&format!("menu.lines.{item}"))?;
    ui.expect_absent("menu.lines")?;
    ui.expect_focused("doc.source")
}

/// Selects everything to read the source's text, then returns to its start.
pub fn expect_document(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", text)?;
    ui.press("ctrl-home")
}

pub(super) fn expect_active_source(ui: &mut Ui<'_>, path: &str) -> Outcome {
    ui.wait_for(&format!("the focused editor for {path}"), |frame| {
        frame
            .with_prefix("doc.tab.projects.source:")
            .iter()
            .any(|tab| tab.selected && tab.id.ends_with(path))
            && frame
                .find("doc.source")
                .is_some_and(|editor| editor.focused)
    })?;
    Ok(())
}

/// With the editor on the cursor line, checks that line and its number.
pub(super) fn expect_line(ui: &mut Ui<'_>, number: usize, text: &str) -> Outcome {
    ui.expect_text("doc.source", text)?;
    ui.expect_text_contains("doc.position", &format!("Ln {number}, "))
}

/// Indent, Outdent and Toggle Comment on the second line of the four lines,
/// by menu and by shortcut.
pub fn indent_and_comment_lines(ui: &mut Ui<'_>) -> Outcome {
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    ui.press("down")?;
    choose_lines(ui, "indent")?;
    expect_line(ui, 2, "    beta")?;
    ui.press("ctrl-shift-c")?;
    expect_line(ui, 2, "    // beta")?;
    choose_edit(ui, "toggle-comment")?;
    expect_line(ui, 2, "    beta")?;
    ui.press("ctrl-shift-c")?;
    expect_line(ui, 2, "    // beta")?;
    ui.press("alt-shift-left")?;
    expect_line(ui, 2, "// beta")?;
    ui.press("alt-shift-right")?;
    expect_line(ui, 2, "    // beta")?;
    choose_lines(ui, "outdent")?;
    expect_line(ui, 2, "// beta")?;
    ui.checkpoint("indented-and-commented")
}

/// Move Line Down and Up by shortcut and menu, from the commented second line
/// to the bottom and back, which the last line refuses.
pub fn move_lines(ui: &mut Ui<'_>) -> Outcome {
    ui.press("alt-shift-down")?;
    expect_line(ui, 3, "// beta")?;
    choose_lines(ui, "move-line-down")?;
    expect_line(ui, 4, "// beta")?;
    ui.press("alt-shift-down")?;
    ui.expect_text_contains("status.message", "Already at the last line")?;
    expect_line(ui, 4, "// beta")?;
    ui.press("alt-shift-up")?;
    expect_line(ui, 3, "// beta")?;
    choose_lines(ui, "move-line-up")?;
    expect_line(ui, 2, "// beta")?;
    expect_document(ui, "alpha\n// beta\ngamma\ndelta")?;
    ui.checkpoint("lines-moved")
}

/// Toggle Comment on three selected lines, which one undo reverts.
pub fn comment_selected_lines(ui: &mut Ui<'_>) -> Outcome {
    for _ in 0..3 {
        ui.press("shift-down")?;
    }
    ui.press("ctrl-shift-c")?;
    ui.expect_text("doc.selection", "// alpha\n// // beta\n// gamma\n")?;
    ui.press("ctrl-z")?;
    expect_document(ui, "alpha\n// beta\ngamma\ndelta")
}

/// Duplicate Line by shortcut and menu, then Delete Line on one line and on a
/// selection of two, which one undo restores.
pub fn duplicate_and_delete_lines(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-shift-down")?;
    expect_line(ui, 2, "alpha")?;
    ui.press("down")?;
    choose_lines(ui, "duplicate-line")?;
    expect_line(ui, 4, "// beta")?;
    expect_document(ui, "alpha\nalpha\n// beta\n// beta\ngamma\ndelta")?;
    for _ in 0..3 {
        ui.press("down")?;
    }
    ui.press("ctrl-e")?;
    expect_line(ui, 4, "gamma")?;
    ui.press("shift-down")?;
    ui.press("shift-down")?;
    ui.expect_text("doc.selection", "gamma\ndelta")?;
    choose_lines(ui, "delete-line")?;
    expect_line(ui, 3, "// beta")?;
    expect_document(ui, "alpha\nalpha\n// beta")?;
    ui.press("ctrl-z")?;
    expect_document(ui, "alpha\nalpha\n// beta\ngamma\ndelta")?;
    ui.checkpoint("lines-duplicated-and-deleted")
}

/// Every line command on the four lines, by menu, shortcut and selection.
pub fn edit_lines(ui: &mut Ui<'_>) -> Outcome {
    prepare_line_source(ui)?;
    indent_and_comment_lines(ui)?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    move_lines(ui)?;
    comment_selected_lines(ui)?;
    duplicate_and_delete_lines(ui)
}

/// File opened through the system picker in the sample language scenario.
pub const SAMPLE_SOURCE: &str = "example.rws";

/// Changes an open sample script and selects the result.
pub fn type_sample_language(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text("doc.language", "sample-script")?;
    ui.expect_text("doc.source", "start")?;
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", "start")?;
    ui.press("backspace")?;
    ui.type_text("<")?;
    ui.expect_text("doc.source", "<>")?;
    ui.type_text("item")?;
    ui.type_text(">")?;
    ui.expect_text("doc.source", "<item>")?;
    ui.expect_text_contains("doc.position", "Col 7")?;
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", "<item>")
}

/// Comments the selected sample script with the editor shortcut.
pub fn comment_sample_language(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-shift-c")?;
    ui.expect_text("doc.source", "# <item>")
}

/// Types a small Rust function and checks what the brackets, quotes and Enter
/// do on the way, then the matching bracket the cursor marks.
pub fn type_rust_and_match_brackets(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text("fn main(")?;
    ui.expect_text("doc.source", "fn main()")?;
    ui.type_text(")")?;
    ui.expect_text("doc.source", "fn main()")?;
    ui.expect_text_contains("doc.position", "Col 10")?;
    ui.type_text(" {")?;
    ui.expect_text("doc.source", "fn main() {}")?;
    ui.press("enter")?;
    expect_line(ui, 2, "    ")?;
    ui.expect_text_contains("doc.position", "Col 5")?;
    ui.type_text("let s = \"x")?;
    ui.expect_text("doc.source", "    let s = \"x\"")?;
    ui.type_text("\";")?;
    ui.expect_text("doc.source", "    let s = \"x\";")?;
    ui.press("enter")?;
    expect_line(ui, 3, "    ")?;
    ui.type_text("let r: &'a str;")?;
    ui.expect_text("doc.source", "    let r: &'a str;")?;
    ui.press("enter")?;
    ui.type_text("let c = ')';")?;
    ui.expect_text("doc.source", "    let c = ')';")?;
    expect_document(
        ui,
        "fn main() {\n    let s = \"x\";\n    let r: &'a str;\n    let c = ')';\n}",
    )?;
    ui.expect_text("doc.brackets", "")?;
    ui.press("end")?;
    ui.expect_text("doc.brackets", "1:11 5:1")?;
    ui.checkpoint("brackets-matched")?;
    ui.press("home")?;
    for _ in 0..8 {
        ui.press("right")?;
    }
    ui.expect_text("doc.brackets", "1:8 1:9")?;
    ui.press("right")?;
    ui.expect_text("doc.brackets", "1:8 1:9")?;
    ui.press("right")?;
    ui.expect_text("doc.brackets", "1:11 5:1")?;
    ui.press("right")?;
    ui.press("right")?;
    ui.expect_text("doc.brackets", "")?;
    ui.press("ctrl-end")?;
    ui.expect_text("doc.brackets", "1:11 5:1")?;
    // A bracket inside a character literal is not code.
    ui.press("ctrl-g")?;
    ui.type_text("4:15")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.position", "Ln 4, Col 15")?;
    ui.expect_text("doc.brackets", "")
}

/// Replaces the active source's text with `text`, which opens a block, and
/// checks that Enter and then Tab insert `after_enter` and `after_tab`.
pub fn indent_after_brace(
    ui: &mut Ui<'_>,
    text: &str,
    after_enter: &str,
    after_tab: &str,
) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.press("enter")?;
    ui.expect_text("doc.source", after_enter)?;
    ui.press("tab")?;
    ui.expect_text("doc.source", after_tab)
}

/// Element id of the context menu of Projects nodes.
pub(super) const PROJECT_MENU: &str = "context.tree.projects.tree";

/// Element id of the context menu of the editor.
const EDITOR_MENU: &str = "context.editor";

/// The item `item` of the open context menu `menu`.
fn context_item(menu: &str, item: &str) -> String {
    format!("{menu}.{item}")
}

/// Clicks item `item` of the open context menu `menu` and checks that the
/// menu closed and the click ran `command`.
pub(super) fn choose_context(ui: &mut Ui<'_>, menu: &str, item: &str, command: &str) -> Outcome {
    let item = context_item(menu, item);
    let mark = ui.trace_mark()?;
    ui.click(&item)?;
    ui.expect_absent(menu)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", &item), ("command.executed", command)],
    )
}

/// Where a right-click lands on the character after the caret: just right
/// of the caret's left edge, halfway down its line.
pub(super) fn caret_point(ui: &mut Ui<'_>) -> Outcome<(f32, f32)> {
    let caret = ui.visible("doc.caret")?;
    let place = caret.visible.expect("`visible` returned it");
    Ok((place.x + 1., place.y + place.height / 2.))
}

/// Moves the cursor of the focused source to `line` and `column` with the
/// keyboard and returns where a right-click lands there.
pub(super) fn caret_at(ui: &mut Ui<'_>, line: usize, column: usize) -> Outcome<(f32, f32)> {
    ui.press("ctrl-home")?;
    for _ in 1..line {
        ui.press("down")?;
    }
    for _ in 1..column {
        ui.press("right")?;
    }
    ui.expect_text_contains("doc.position", &format!("Ln {line}, Col {column}"))?;
    caret_point(ui)
}

/// Opens the editor's context menu at `point` and checks that the cursor
/// moved to `place`, such as `Ln 2, Col 30`, first.
fn right_click_text(ui: &mut Ui<'_>, point: (f32, f32), place: &str) -> Outcome {
    ui.right_click_at(point.0, point.1)?;
    ui.expect_present(EDITOR_MENU)?;
    ui.expect_text_contains("doc.position", place)
}

/// Moves away before asking the language command to act at the right-click.
pub(super) fn ask_editor_context(
    ui: &mut Ui<'_>,
    point: (f32, f32),
    place: &str,
    item: &str,
) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    right_click_text(ui, point, place)?;
    choose_context(ui, EDITOR_MENU, item, &format!("language-server.{item}"))
}
