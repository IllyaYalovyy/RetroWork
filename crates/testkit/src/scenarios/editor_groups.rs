//! Two editor groups in one window, side by side or one above the other.

use super::*;

pub(super) const SCENARIO: HeadlessScenario = HeadlessScenario {
    name: "editor-groups",
    proves: "a tab's context menu, the Window menu and their shortcuts split the editor area right and down; files open in the group with the focus from Files and Problems; a click or a shortcut moves the focus, and typing, Go to Line, Find, Files and diagnostics follow it; one unsaved file shown twice shares its text, save state and undo, while each view keeps its caret and scrolling, and the other view stays usable when one closes; the divider and Grow and Shrink Group resize the groups; Close Group, closing a group's last tab and Reset Layout leave one group with every document open",
    start: HeadlessStart::EditorGroups,
    steps: editor_groups,
};

/// The prefixes of the ids in the first and in the second group.
const FIRST: &str = "doc";
const SECOND: &str = "doc2";
const MAIN: &str = "src/main.rs";
const NOTES: &str = "src/notes.rs";
const TAB_MENU: &str = "context.tab";
const FILES: &str = "view.projects.files.node.";
/// rust-analyzer's error for `area(2.5)` in `main.rs`, and its place.
const ERROR: &str = "expected u32, found f64";
const ERROR_PLACE: &str = "src/main.rs:4:22";

/// Waits for the tab of the fixture file at `path` in the group whose ids
/// start with `group`, and returns its id.
fn tab(ui: &mut Ui<'_>, group: &str, path: &str) -> Outcome<String> {
    let prefix = format!("{group}.tab.projects.source:");
    let ending = format!("/groups/{path}");
    let find = |snapshot: &UiSnapshot| {
        (snapshot.with_prefix(&prefix).into_iter())
            .find(|tab| tab.id.ends_with(&ending))
            .map(|tab| tab.id.clone())
    };
    let what = format!("the tab of {path} in `{group}`");
    let snapshot = ui.wait_for(&what, |snapshot| find(snapshot).is_some())?;
    Ok(find(&snapshot).expect("the condition found it"))
}

/// Waits until the tab of the fixture file at `path` is in front in `group`.
fn expect_front(ui: &mut Ui<'_>, group: &str, path: &str) -> Outcome {
    let tab = tab(ui, group, path)?;
    ui.expect_selected(&tab, true)
}

/// Clicks the tab of the fixture file at `path` in `group`.
fn click_tab(ui: &mut Ui<'_>, group: &str, path: &str) -> Outcome {
    let tab = tab(ui, group, path)?;
    ui.click(&tab)
}

/// Opens the fixture file at `path` from Files with a double-click and waits
/// until its tab is in front in `group`, the group with the focus.
fn open_file(ui: &mut Ui<'_>, group: &str, path: &str) -> Outcome {
    browse_files(ui, "src")?;
    let node = file_node(path);
    reveal_project_item(ui, &node)?;
    ui.double_click(&node)?;
    expect_front(ui, group, path)
}

/// Waits until `group`, one of two, has the focus and its editor the keyboard.
fn expect_focus(ui: &mut Ui<'_>, group: &str) -> Outcome {
    let other = if group == FIRST { SECOND } else { FIRST };
    ui.expect_selected(&format!("{group}.group"), true)?;
    ui.expect_selected(&format!("{other}.group"), false)?;
    ui.expect_focused(&format!("{group}.source"))
}

/// Moves the caret in `group` with Ctrl+G and checks that its status names
/// `place`.
fn go_to_line(ui: &mut Ui<'_>, group: &str, typed: &str, place: &str) -> Outcome {
    let field = format!("{group}.goto.line");
    ui.press("ctrl-g")?;
    ui.expect_focused(&field)?;
    type_query(ui, typed)?;
    ui.press("enter")?;
    ui.expect_absent(&field)?;
    ui.expect_text_contains(&format!("{group}.position"), place)
}

/// Waits until the caret in `group` is drawn at `caret` again, which shows
/// that the view is scrolled as it was.
fn expect_caret_at(ui: &mut Ui<'_>, group: &str, caret: &Rect) -> Outcome {
    let id = format!("{group}.caret");
    ui.wait_for(
        &format!("the caret in `{group}` where it was"),
        |snapshot| {
            (snapshot.find(&id)).is_some_and(|node| {
                node.visible.is_some()
                    && (node.bounds.x - caret.x).abs() < 0.5
                    && (node.bounds.y - caret.y).abs() < 0.5
            })
        },
    )
    .map(drop)
}

/// Right-clicks `tab` and chooses `item` of its context menu, which runs
/// `command`.
fn choose_for_tab(ui: &mut Ui<'_>, tab: &str, item: &str, command: &str) -> Outcome {
    ui.right_click(tab)?;
    choose_context(ui, TAB_MENU, item, command)
}

/// Waits until the second group is beside the first, to its right when
/// `right`, or else below it.
fn expect_axis(ui: &mut Ui<'_>, right: bool) -> Outcome {
    let what = if right { "on the right" } else { "below" };
    ui.wait_for(&format!("the second group {what}"), |snapshot| {
        let (Some(first), Some(second)) = (snapshot.find("doc.group"), snapshot.find("doc2.group"))
        else {
            return false;
        };
        let (first, second) = (first.bounds, second.bounds);
        if right {
            (second.x - (first.x + first.width)).abs() <= 2. && (second.y - first.y).abs() <= 1.
        } else {
            (second.y - (first.y + first.height)).abs() <= 2. && (second.x - first.x).abs() <= 1.
        }
    })
    .map(drop)
}

/// Opens the fixture project and both of its files in one group, and shows
/// the notes on the right as well, from the tab's context menu.
pub fn prepare_groups(ui: &mut Ui<'_>) -> Outcome {
    open_project(ui, "groups", "groups")?;
    open_file(ui, FIRST, MAIN)?;
    open_file(ui, FIRST, NOTES)?;
    ui.expect_absent("doc2.group")?;
    let notes = tab(ui, FIRST, NOTES)?;
    choose_for_tab(ui, &notes, "split-right", "view.split-right")?;
    expect_front(ui, SECOND, NOTES)?;
    ui.expect_selected(&notes, true)?;
    expect_axis(ui, true)?;
    expect_focus(ui, SECOND)?;
    ui.expect_text("status.message", "notes.rs is also shown on the right")
}

/// Clicks the tab of `main.rs` in the first group while the second group has
/// the focus, and waits until the first group shows it with the keyboard.
pub fn switch_group_tab(ui: &mut Ui<'_>) -> Outcome {
    let main = tab(ui, FIRST, MAIN)?;
    let mark = ui.trace_mark()?;
    ui.click(&main)?;
    ui.expect_selected(&main, true)?;
    expect_focus(ui, FIRST)?;
    ui.expect_trace(
        mark,
        &[
            ("group.focused", "first"),
            ("document.activated", "groups/src/main.rs"),
        ],
    )
}

pub(super) fn editor_groups(ui: &mut Ui<'_>) -> Outcome {
    prepare_groups(ui)?;
    ui.checkpoint("split-right")?;
    switch_group_tab(ui)?;
    expect_front(ui, SECOND, NOTES)?;
    let main_place = ui.visible("doc.position")?.label;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text_contains("doc.diagnostics", ERROR)
    })?;
    ui.expect_text("doc2.diagnostics", "")?;
    follow::expect_current(ui, FILES, Some("p1/files/file:src/main.rs"))?;
    ui.checkpoint("two-files")?;
    two_files_follow_the_focus(ui, &main_place)?;
    one_file_twice(ui)?;
    covered_tab_keeps_its_place(ui)?;
    arrange_groups_in_the_window(ui)
}

/// Files, typing, navigation, Find and a problem's place follow the group
/// with the focus. The first group shows `main.rs` at `main_place`.
fn two_files_follow_the_focus(ui: &mut Ui<'_>, main_place: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-shift-o")?;
    expect_focus(ui, SECOND)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-alt-shift-o"),
            ("group.focused", "second"),
        ],
    )?;
    follow::expect_current(ui, FILES, Some("p1/files/file:src/notes.rs"))?;

    ui.type_text("typed ")?;
    ui.expect_text("doc2.source", "typed pub const LINES: u32 = 120;")?;
    ui.expect_text("doc2.save-state", "Modified")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc2.source", "pub const LINES: u32 = 120;")?;

    go_to_line(ui, SECOND, "60", "Ln 60, Col 1")?;
    ui.expect_text("doc2.source", "// Note 60.")?;
    ui.expect_text("doc.position", main_place)?;
    ui.press("ctrl-f")?;
    ui.expect_focused("doc2.find.query")?;
    ui.expect_absent("doc.find.query")?;
    ui.press("escape")?;
    ui.expect_absent("doc2.find.query")?;
    ui.expect_focused("doc2.source")?;

    // A problem opens in the group with the focus, which moves to its place.
    ui.click(PROBLEMS_TAB)?;
    let problem = row_where(ui, PROBLEM_ROW, |cells| {
        cells.starts_with(&format!("error\t{ERROR}\t{ERROR_PLACE}"))
    })?;
    ui.click(&problem)?;
    expect_front(ui, SECOND, MAIN)?;
    ui.expect_text_contains("doc2.position", "Ln 4, Col 22")?;
    ui.expect_text_contains("doc2.diagnostics", ERROR)?;
    ui.expect_text("doc.position", main_place)?;
    ui.expect_selected("doc2.group", true)?;
    ui.checkpoint("problem-in-focused-group")
}

/// Both groups show the notes: one text, save state and history, with a
/// caret and scrolling of their own. Closing one view leaves the other.
fn one_file_twice(ui: &mut Ui<'_>) -> Outcome {
    click_tab(ui, SECOND, NOTES)?;
    expect_focus(ui, SECOND)?;
    ui.expect_text_contains("doc2.position", "Ln 60, Col 1")?;
    let notes = tab(ui, FIRST, NOTES)?;
    ui.click(&notes)?;
    expect_focus(ui, FIRST)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    ui.expect_text_contains("doc2.position", "Ln 60, Col 1")?;
    let caret = ui.visible("doc.caret")?.bounds;

    // Each view keeps its caret and scrolling while a tab covers it.
    let second = ui.visible("doc2.caret")?.bounds;
    click_tab(ui, SECOND, MAIN)?;
    expect_focus(ui, SECOND)?;
    click_tab(ui, FIRST, MAIN)?;
    expect_focus(ui, FIRST)?;
    click_tab(ui, SECOND, NOTES)?;
    expect_focus(ui, SECOND)?;
    ui.expect_text_contains("doc2.position", "Ln 60, Col 1")?;
    ui.click(&notes)?;
    expect_focus(ui, FIRST)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    expect_caret_at(ui, FIRST, &caret)?;
    expect_caret_at(ui, SECOND, &second)?;

    // A word typed in the second view is in both, and is unsaved in both.
    ui.press("ctrl-alt-shift-o")?;
    expect_focus(ui, SECOND)?;
    ui.type_text("edited ")?;
    ui.expect_text("doc2.source", "edited // Note 60.")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.expect_text("doc2.save-state", "Modified")?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    expect_caret_at(ui, FIRST, &caret)?;
    ui.checkpoint("one-file-twice")?;

    // The first view takes the word back in one step, and redoes it.
    ui.press("ctrl-alt-shift-o")?;
    expect_focus(ui, FIRST)?;
    ui.expect_text_contains("doc2.position", "Ln 60, Col 8")?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc2.source", "// Note 60.")?;
    ui.press("ctrl-y")?;
    ui.expect_text("doc2.source", "edited // Note 60.")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_text("doc2.save-state", "Saved")?;

    // The other view keeps the document, its history and its editing.
    let mark = ui.trace_mark()?;
    ui.click(&format!("{notes}.close"))?;
    ui.expect_absent(&notes)?;
    ui.expect_trace(mark, &[("document.view-closed", "first")])?;
    expect_front(ui, FIRST, MAIN)?;
    click_tab(ui, SECOND, NOTES)?;
    expect_focus(ui, SECOND)?;
    ui.press("ctrl-z")?;
    ui.expect_text("doc2.source", "// Note 60.")?;
    ui.press("ctrl-y")?;
    ui.expect_text("doc2.source", "edited // Note 60.")?;
    ui.press("home")?;
    ui.type_text("again ")?;
    ui.expect_text("doc2.source", "again edited // Note 60.")?;
    ui.press("ctrl-s")?;
    ui.expect_text("doc2.save-state", "Saved")?;
    ui.checkpoint("one-view-closed")
}

/// A tab behind another keeps its caret and scrolling while the other group
/// opens the file for the first time and moves there.
fn covered_tab_keeps_its_place(ui: &mut Ui<'_>) -> Outcome {
    let second = ui.visible("doc2.caret")?.bounds;
    click_tab(ui, SECOND, MAIN)?;
    click_tab(ui, FIRST, MAIN)?;
    expect_focus(ui, FIRST)?;
    open_file(ui, FIRST, NOTES)?;
    expect_focus(ui, FIRST)?;
    go_to_line(ui, FIRST, "100", "Ln 100, Col 1")?;
    click_tab(ui, SECOND, NOTES)?;
    expect_focus(ui, SECOND)?;
    ui.expect_text_contains("doc2.position", "Ln 60, Col 7")?;
    expect_caret_at(ui, SECOND, &second)?;
    ui.expect_text_contains("doc.position", "Ln 100, Col 1")?;
    ui.expect_text("doc.source", "// Note 100.")?;
    ui.checkpoint("covered-tabs-keep-their-places")
}

/// The divider and the Window menu size the groups; the keyboard, the Window
/// menu and the tab's context menu close them and split again; Reset Layout
/// leaves one group.
fn arrange_groups_in_the_window(ui: &mut Ui<'_>) -> Outcome {
    let first = ui.visible("doc.group")?.bounds;
    let area = first.width + ui.visible("doc2.group")?.bounds.width;
    let (x, y) = (first.x + first.width, first.y + first.height / 2.);
    let mark = ui.trace_mark()?;
    ui.drag((x, y), (x + 80., y))?;
    let wider = ui.expect_extent("doc.group", false, first.width + 80.)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", "doc.divider"), ("group.resized", "")],
    )?;
    click_tab(ui, FIRST, MAIN)?;
    expect_focus(ui, FIRST)?;
    choose(ui, "window", "grow-group")?;
    ui.expect_extent("doc.group", false, wider.width + 0.1 * area)?;
    choose(ui, "window", "shrink-group")?;
    ui.expect_extent("doc.group", false, wider.width)?;
    choose(ui, "window", "focus-other-group")?;
    expect_focus(ui, SECOND)?;
    ui.checkpoint("groups-resized")?;

    // Closing the second group moves its tabs to the first.
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-shift-w")?;
    ui.expect_absent("doc2.group")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-alt-shift-w"),
            ("group.closed", "second"),
        ],
    )?;
    ui.expect_text(
        "status.message",
        "Closed the editor group; its documents stay open",
    )?;
    expect_front(ui, FIRST, NOTES)?;
    tab(ui, FIRST, MAIN)?;
    ui.expect_focused("doc.source")?;

    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-shift-d")?;
    expect_axis(ui, false)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-alt-shift-d"),
            ("group.split", "down"),
        ],
    )?;
    expect_front(ui, SECOND, NOTES)?;
    expect_focus(ui, SECOND)?;
    ui.checkpoint("split-down")?;
    choose(ui, "window", "close-group")?;
    ui.expect_absent("doc2.group")?;

    ui.press("ctrl-alt-shift-v")?;
    expect_axis(ui, true)?;
    let notes = tab(ui, SECOND, NOTES)?;
    choose_for_tab(ui, &notes, "close-group", "view.close-group")?;
    ui.expect_absent("doc2.group")?;

    let main = tab(ui, FIRST, MAIN)?;
    choose_for_tab(ui, &main, "split-down", "view.split-down")?;
    expect_axis(ui, false)?;
    expect_front(ui, SECOND, MAIN)?;
    // Splitting again turns the groups and gives the first one the focus.
    choose(ui, "window", "split-right")?;
    expect_axis(ui, true)?;
    expect_focus(ui, FIRST)?;

    // Closing the only tab of a group closes the group.
    let main = tab(ui, SECOND, MAIN)?;
    choose_for_tab(ui, &main, "close-document", "workbench.close-document")?;
    ui.expect_absent("doc2.group")?;
    expect_front(ui, FIRST, MAIN)?;
    tab(ui, FIRST, NOTES)?;

    choose(ui, "window", "split-down")?;
    expect_axis(ui, false)?;
    ui.press("ctrl-0")?;
    ui.expect_absent("doc2.group")?;
    tab(ui, FIRST, NOTES)?;
    tab(ui, FIRST, MAIN)?;
    ui.checkpoint("one-group-again")
}

/// The id of the tab of the API log in the second group.
fn second_api_tab() -> String {
    format!("{SECOND}{}", &TAB_API[FIRST.len()..])
}

/// Shows the API log below the authentication log, makes the lower group
/// larger from the Window menu and gives the upper group the focus with the
/// authentication log in front.
pub fn arrange_groups(ui: &mut Ui<'_>) -> Outcome {
    choose_for_tab(ui, TAB_API, "split-down", "view.split-down")?;
    ui.expect_selected(&second_api_tab(), true)?;
    expect_axis(ui, false)?;
    choose(ui, "window", "grow-group")?;
    ui.click(TAB_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_selected("doc.group", true)?;
    expect_group_shares(ui)
}

/// Checks the groups [`arrange_groups`] left behind.
pub fn expect_arranged_groups(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_selected(&second_api_tab(), true)?;
    ui.expect_selected("doc.group", true)?;
    ui.expect_selected("doc2.group", false)?;
    expect_axis(ui, false)?;
    expect_group_shares(ui)
}

/// Waits until the upper group takes 40% of the document area.
fn expect_group_shares(ui: &mut Ui<'_>) -> Outcome {
    ui.wait_for("the upper group to take 40% of the area", |snapshot| {
        let (Some(first), Some(second)) = (snapshot.find("doc.group"), snapshot.find("doc2.group"))
        else {
            return false;
        };
        let (first, second) = (first.bounds.height, second.bounds.height);
        (first - 0.4 * (first + second)).abs() <= 1.5
    })
    .map(drop)
}
