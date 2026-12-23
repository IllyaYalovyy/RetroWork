//! Steps that wait for rust-analyzer and ask it for completions, renames,
//! documentation, module trees and navigation.

use super::*;

const ANALYSIS_STATUS: &str = "status.analysis";

/// Element id of the Language Servers tab in the bottom dock.
pub const LANGUAGE_SERVERS_TAB: &str = "dock.bottom.tab.language-server.servers";

/// Element id of the first server in the Language Servers view.
pub const LANGUAGE_SERVER_ROW: &str = "view.language-server.servers.row.0";

/// How long rust-analyzer may take to start for the fixture workspace and
/// to answer. Its first analysis runs `cargo metadata` and loads the
/// standard library, which takes more than a minute on a host busy with the
/// other tests of the suite.
pub(super) const RUST_ANALYZER_PATIENCE: Duration = Duration::from_secs(180);

/// Waits until the view shows one rust-analyzer at the workspace root with
/// the expected state, document count and restart count.
pub(super) fn expect_rust_analyzer(
    ui: &mut Ui<'_>,
    state: &str,
    documents: &str,
    restarts: &str,
) -> Outcome {
    expect_rust_analyzer_at(ui, "/workspace", state, documents, restarts)
}

fn expect_rust_analyzer_at(
    ui: &mut Ui<'_>,
    root_suffix: &str,
    state: &str,
    documents: &str,
    restarts: &str,
) -> Outcome {
    let expected =
        format!("rust-analyzer {state} with {documents} documents after {restarts} restarts");
    ui.wait_for(&expected, |snapshot| {
        if snapshot
            .with_prefix("view.language-server.servers.row.")
            .len()
            != 1
        {
            return false;
        }
        let Some(value) = snapshot
            .find(LANGUAGE_SERVER_ROW)
            .and_then(|row| row.value.as_deref())
        else {
            return false;
        };
        let cells: Vec<&str> = value.split('\t').collect();
        cells.len() == 5
            && cells[0] == "rust-analyzer"
            && cells[1].ends_with(root_suffix)
            && cells[2] == state
            && cells[3] == documents
            && cells[4] == restarts
    })
    .map(drop)
}

/// Element id of the Navigation tab in the bottom dock.
pub const NAVIGATION_TAB: &str = "dock.bottom.tab.language-server.locations";

/// Prefix of the rows of the Navigation view.
pub(super) const NAVIGATION_ROW: &str = "view.language-server.locations.row.";

/// Prefix of the rows of the Problems view.
pub(super) const PROBLEM_ROW: &str = "view.projects.problems.row.";

const MODULE_LIB: &str = "target:module-tree:lib:module_tree";

pub(super) const LIB_MODULES: &str = "source-trees/target:module-tree:lib:module_tree";

/// Positions the pointer target for the module tree disclosure.
pub fn prepare_module_tree(ui: &mut Ui<'_>) -> Outcome {
    ui.click(PROJECTS_TAB)?;
    reveal_project_item(ui, &project_node(MODULE_LIB))
}

/// Discloses the library, proving the pointer reached its crate row.
pub fn expand_module_tree(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    let row = project_node(MODULE_LIB);
    ui.click(&format!("{row}.disclosure"))?;
    ui.expect_trace(
        mark,
        &[(
            "project.source-tree-toggled",
            "p1/target:module-tree:lib:module_tree",
        )],
    )?;
    ui.expect_text(&row, "expanded")
}

pub(super) fn expect_module_source(
    ui: &mut Ui<'_>,
    file: &str,
    line: &str,
    position: &str,
) -> Outcome {
    let suffix = format!("/fixtures/module-tree/src/{file}");
    let caret = format!(" · {position} · ");
    ui.wait_for(&format!("{file} at {position} on {line:?}"), |snapshot| {
        snapshot
            .with_prefix("doc.tab.projects.source:")
            .iter()
            .any(|tab| tab.selected && tab.id.ends_with(&suffix))
            && snapshot
                .text("doc.source")
                .is_some_and(|text| text.contains(line))
            && snapshot
                .text("doc.position")
                .is_some_and(|text| text.contains(&caret))
    })?;
    Ok(())
}

const OUTLINE_TAB: &str = "dock.left-lower.tab.language-server.outline";

/// Hides Outline or shows it again with its shortcut.
pub fn toggle_outline_by_shortcut(ui: &mut Ui<'_>, shown: bool) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-alt-u")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-alt-u"),
            ("command.executed", "language-server.show-outline"),
        ],
    )?;
    if shown {
        ui.expect_selected(OUTLINE_TAB, true)
    } else {
        ui.expect_absent(OUTLINE_TAB)
    }
}

/// Workbench probe for the list at the caret.
pub const SOURCE_CHOICES: &str = "source.choices";

/// Prefix of the probes for visible completion rows.
pub const COMPLETION_ROW: &str = "source.choices.row.";

fn visible_source_choice(snapshot: &UiSnapshot, matches: impl Fn(&str) -> bool) -> Option<&str> {
    snapshot
        .with_prefix(COMPLETION_ROW)
        .into_iter()
        .find(|node| node.visible.is_some() && matches(&node.label))
        .map(|node| node.id.as_str())
}

fn greeting_completion(snapshot: &UiSnapshot) -> bool {
    visible_source_choice(snapshot, |label| label.starts_with("greeting")).is_some()
}

/// The Apply button for a checked workspace change.
pub const EDIT_APPLY: &str = "view.language-server.assist.preview.apply";

/// Gives the multi-file diff room in the dock using its normal divider.
pub fn enlarge_edit_preview(ui: &mut Ui<'_>) -> Outcome {
    enlarge_bottom_dock(ui, 155.)
}

fn enlarge_bottom_dock(ui: &mut Ui<'_>, height: f32) -> Outcome {
    let bottom = ui.visible("dock.bottom")?.bounds;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, y - height))?;
    ui.expect_extent("dock.bottom", true, bottom.height + height)
        .map(drop)
}

/// Opens a cross-package preview by mouse or keyboard, with the library closed.
pub fn prepare_workspace_rename(ui: &mut Ui<'_>, by_keyboard: bool) -> Outcome {
    prepare_rust_assistance(ui)?;
    request_rename(ui, by_keyboard, "salutation")?;
    expect_preview_files(ui, &["app/src/main.rs", "greeter/src/lib.rs"])
}

fn request_rename(ui: &mut Ui<'_>, by_keyboard: bool, name: &str) -> Outcome {
    let rename = Control::new("f2", "rename", "rename");
    assist_until_then(
        ui,
        &rename,
        by_keyboard,
        |snapshot| snapshot.find(EDIT_APPLY).is_some(),
        |ui| {
            ui.expect_focused(ASSISTANCE_INPUT)?;
            ui.press("ctrl-a")?;
            ui.type_text(name)?;
            ui.press("enter")
        },
    )
}

fn expect_preview_files(ui: &mut Ui<'_>, paths: &[&str]) -> Outcome {
    ui.wait_for(
        &format!("line changes to {}", paths.join(", ")),
        |snapshot| {
            let files = snapshot.with_prefix("view.language-server.assist.preview.file.");
            paths.iter().all(|path| {
                files.iter().any(|file| {
                    file.label.ends_with(path)
                        && file
                            .value
                            .as_deref()
                            .is_some_and(|value| value.starts_with('+') && !value.starts_with("+0"))
                })
            })
        },
    )
    .map(drop)
}

/// Element id of the Assistance tab in the bottom dock.
pub const ASSISTANCE_TAB: &str = "dock.bottom.tab.language-server.assist";

/// Prefix of the lines of the Assistance view.
const ASSISTANCE_LINE: &str = "view.language-server.assist.node.";

/// Element id of the Assistance view's input field, which takes a new name.
const ASSISTANCE_INPUT: &str = "view.language-server.assist.input";

/// Places the caret on the workspace function whose documentation is requested.
pub fn prepare_rust_assistance(ui: &mut Ui<'_>) -> Outcome {
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;
    ui.click(ASSISTANCE_TAB)?;
    ui.expect_selected(ASSISTANCE_TAB, true)?;

    // `greeting` in `greeter::greeting("RetroWork")` on line 2.
    let column = 30;
    let mark = ui.trace_mark()?;
    place_cursor(ui, 2, column)?;
    ui.expect_trace_count(mark, "ui.key_down", "right", column - 1)
}

/// A command of the Code menu with its shortcut.
struct Control {
    shortcut: &'static str,
    /// The menu item, and the end of the command's id.
    item: &'static str,
    command: String,
}

impl Control {
    fn new(shortcut: &'static str, item: &'static str, command: &str) -> Self {
        Self {
            shortcut,
            item,
            command: format!("language-server.{command}"),
        }
    }
}

/// The lines of the Assistance view, the heading first.
fn assistance(snapshot: &UiSnapshot) -> Vec<&str> {
    (snapshot.with_prefix(ASSISTANCE_LINE).into_iter())
        .map(|line| line.label.as_str())
        .collect()
}

/// Fails if the cursor's line of the active source contains `part`.
fn expect_line_without(ui: &mut Ui<'_>, part: &str) -> Outcome {
    let line = ui.visible("doc.source")?.value.unwrap_or_default();
    if line.contains(part) {
        return Err(format!("`{part}` is in the line {line:?}"));
    }
    Ok(())
}

/// Moves the cursor of the active source to `line` and `column` with the
/// keyboard.
pub(super) fn place_cursor(ui: &mut Ui<'_>, line: usize, column: usize) -> Outcome {
    const RIGHT_PRESSES_PER_BATCH: usize = 8;

    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    for _ in 1..line {
        ui.press("down")?;
    }
    // GPUI can lay out the workbench between consecutive key events.
    // Observing the caret between batches limits the layout work that can
    // queue ahead of one automation reply.
    let mut remaining = column.saturating_sub(1);
    while remaining > RIGHT_PRESSES_PER_BATCH {
        ui.press_repeatedly("right", RIGHT_PRESSES_PER_BATCH)?;
        remaining -= RIGHT_PRESSES_PER_BATCH;
        let reached = column - remaining;
        ui.expect_text_contains("doc.position", &format!("Ln {line}, Col {reached} ·"))?;
    }
    ui.press_repeatedly("right", remaining)?;
    ui.expect_text_contains("doc.position", &format!("Ln {line}, Col {column} ·"))
}

/// Runs the command of `control` with its shortcut or its menu item, and then
/// `then`, such as typing the name a rename asks for, until `answered` holds
/// for what the Assistance view shows. While rust-analyzer loads the
/// workspace its answers fall short, so the command is run again until
/// rust-analyzer has had its full patience.
fn assist_until_then(
    ui: &mut Ui<'_>,
    control: &Control,
    by_keyboard: bool,
    answered: impl Fn(&UiSnapshot) -> bool,
    then: impl Fn(&mut Ui<'_>) -> Outcome,
) -> Outcome {
    let deadline = std::time::Instant::now() + RUST_ANALYZER_PATIENCE;
    loop {
        let mark = ui.trace_mark()?;
        let activation = if by_keyboard {
            ui.press(control.shortcut)?;
            format!("key.{}", control.shortcut)
        } else {
            choose(ui, "code", control.item)?;
            format!("menu.code.{}", control.item)
        };
        ui.expect_trace(mark, &[("ui.activate", &activation)])?;
        if let Some(failure) = ui.command_failure(mark, &control.command)? {
            if !failure.ends_with("rust-analyzer is busy; try again")
                || std::time::Instant::now() >= deadline
            {
                return Err(failure);
            }
            ui.expect_text_contains(ANALYSIS_STATUS, "Analysis ready")?;
            continue;
        }
        ui.expect_trace(mark, &[("command.executed", &control.command)])?;
        then(ui)?;
        let snapshot = ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
            ui.wait_for("an answer from rust-analyzer", |snapshot| {
                let status = snapshot.text("status.message").unwrap_or_default();
                !status.contains("asking about")
                    && !status.contains("enter the new name")
                    && !status.contains("reading the workspace")
            })
        })?;
        if answered(&snapshot) {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "rust-analyzer did not give the expected answer: {:?}, Assistance {:?}, completion {:?}",
                snapshot.text("status.message"),
                assistance(&snapshot),
                snapshot
                    .with_prefix(COMPLETION_ROW)
                    .iter()
                    .map(|row| &row.label)
                    .collect::<Vec<_>>()
            ));
        }
    }
}

/// Whether the greeter library is the selected document, with the cursor
/// on the name of `greeting`.
pub(super) fn in_greeter(snapshot: &UiSnapshot) -> bool {
    snapshot
        .with_prefix("doc.tab.projects.source:")
        .iter()
        .any(|tab| tab.selected && tab.id.ends_with("greeter/src/lib.rs"))
        && snapshot
            .text("doc.position")
            .is_some_and(|text| text.contains("Ln 1, Col 8"))
}

pub(super) fn has_row(snapshot: &UiSnapshot, prefix: &str, wanted: impl Fn(&str) -> bool) -> bool {
    snapshot
        .with_prefix(prefix)
        .iter()
        .any(|row| row.value.as_deref().is_some_and(&wanted))
}

/// Waits for a row whose tab-separated cells satisfy `wanted`, and returns
/// its element id.
pub(super) fn row_where(
    ui: &mut Ui<'_>,
    prefix: &str,
    wanted: impl Fn(&str) -> bool,
) -> Outcome<String> {
    let snapshot = ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.wait_for(&format!("a matching `{prefix}` row"), |snapshot| {
            has_row(snapshot, prefix, &wanted)
        })
    })?;
    Ok(snapshot
        .with_prefix(prefix)
        .into_iter()
        .find(|row| row.value.as_deref().is_some_and(&wanted))
        .expect("the condition found it")
        .id
        .clone())
}

/// Asks rust-analyzer with `ask` until `answered` holds. While it is still
/// loading the workspace it may find nothing, find too little or refuse, so
/// each answer that falls short is followed by the question again, until
/// rust-analyzer has had its full patience. A question still waiting, or a
/// rename still waiting for its name, is not an answer.
pub(super) fn until_answered(
    ui: &mut Ui<'_>,
    ask: impl Fn(&mut Ui<'_>) -> Outcome,
    answered: impl Fn(&UiSnapshot) -> bool,
) -> Outcome {
    let deadline = std::time::Instant::now() + RUST_ANALYZER_PATIENCE;
    loop {
        ask(ui)?;
        let snapshot = ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
            ui.wait_for("an answer from rust-analyzer", |snapshot| {
                answered(snapshot)
                    || snapshot.text("status.message").is_some_and(|status| {
                        !status.contains("asking about")
                            && !status.contains("enter the new name")
                            && !status.contains("reading the workspace")
                    })
            })
        })?;
        if answered(&snapshot) {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            let rows: Vec<&str> = (snapshot.with_prefix(NAVIGATION_ROW).into_iter())
                .filter_map(|row| row.value.as_deref())
                .collect();
            return Err(format!(
                "rust-analyzer did not give the expected answer: {:?}, results {rows:?}",
                snapshot.text("status.message")
            ));
        }
    }
}

/// Opens the workspace fixture and the `main.rs` of its `app` binary, and
/// returns the resource of that document.
pub fn open_workspace_main(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.expect_present(PROJECTS_TAB)?;
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    select_workspace_main(ui)
}

/// Opens the app source from an already restored workspace fixture.
pub fn select_workspace_main(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.double_click(&project_node("target:app:bin:app"))?;
    ui.expect_text_contains("doc.source", "fn main() {")?;
    let (tab, _) = selected_document(ui, "projects.source")?;
    Ok(tab["doc.tab.projects.source:".len()..].to_owned())
}

/// Opens completion at the right-clicked prefix, then removes the test line.
pub fn complete_by_context_menu(ui: &mut Ui<'_>) -> Outcome {
    ui.click("doc.source")?;
    caret_at(ui, 2, 1)?;
    ui.press("end")?;
    ui.press("enter")?;
    ui.type_text("greeter::gre")?;
    let typed = caret_point(ui)?;
    until_answered(
        ui,
        |ui| ask_editor_context(ui, typed, "Ln 3, Col 17", "complete"),
        greeting_completion,
    )?;
    expect_line_without(ui, "greeting")?;
    ui.click("doc.source")?;
    ui.expect_absent(SOURCE_CHOICES)?;
    caret_at(ui, 3, 1)?;
    ui.press("ctrl-e")?;
    ui.expect_text_contains("doc.source", "}")
}
