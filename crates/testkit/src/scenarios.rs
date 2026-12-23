//! User workflows of the demo application, written against the [`Ui`]
//! driver interface. Each scenario runs in one tier: against GPUI's headless
//! test platform, or against the real executable with X11 input.
//!
//! Each scenario starts from a freshly started application with the sample
//! packages. It has no saved state unless its runner saves a project session
//! for it first.

use std::{path::Path, time::Duration};

use retrowork_platform::{DockLayout, ViewLocation};
use retrowork_workbench::semantics::{Rect, UiSnapshot};

use crate::driver::{FileChange, Outcome, Ui};

mod debug;
mod editor_groups;
mod follow;
mod git;
mod installed_modules;
mod panes;
mod shortcuts;
mod terminal;
use editor_groups::editor_groups;
pub use editor_groups::{EDITOR_GROUPS, arrange_groups, expect_arranged_groups};
pub use git::{GIT_REVIEW, seed_git};
pub use installed_modules::browse_installed_modules;
pub use shortcuts::KEYBOARD_SHORTCUTS;
pub use terminal::*;

/// One user workflow.
pub struct Scenario {
    /// Stable name, used on the command line and in reports.
    pub name: &'static str,
    /// What the scenario proves, for reports.
    pub proves: &'static str,
    /// Performs the workflow and checks what the window shows.
    pub run: fn(&mut Ui<'_>) -> Outcome,
    /// Runs only against the real application with operating-system input,
    /// which one everyday Rust workflow needs; every other scenario runs only
    /// headless.
    pub native: bool,
}

/// Element id of `auth.log` in the Sources tree.
pub const SOURCE_AUTH: &str = "view.logs.sources.node.source:auth";
/// Element id of `api.log` in the Sources tree.
pub const SOURCE_API: &str = "view.logs.sources.node.source:api";
/// Element id of `kernel.log` in the Sources tree.
pub const SOURCE_KERNEL: &str = "view.logs.sources.node.source:kernel";
/// Element id of the `auth.log` document tab.
pub const TAB_AUTH: &str = "doc.tab.logs.source:auth";
/// Element id of the `api.log` document tab.
pub const TAB_API: &str = "doc.tab.logs.source:api";
/// Element id of the `kernel.log` document tab.
pub const TAB_KERNEL: &str = "doc.tab.logs.source:kernel";
/// Element id of the Output tab in the bottom dock.
pub const BOTTOM_OUTPUT: &str = "dock.bottom.tab.output";
/// Element id of the Record tab in the bottom dock.
pub const BOTTOM_RECORD: &str = "dock.bottom.tab.logs.record";
/// Element id of the Statistics tab in the bottom dock.
pub const BOTTOM_STATISTICS: &str = "dock.bottom.tab.logstats.statistics";

/// Workbench controls and sample package discovery in a Linux installation.
pub const INSTALLED_APP: &str = "installed-application";

/// Launches, steps, pauses and stops the real Rust debug fixture.
pub const DEBUG_RUST: &str = "debug-rust";

/// Scenarios every driver runs, in the order reports list them.
pub const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: KEYBOARD_SHORTCUTS,
        proves: "opens and searches Keyboard Shortcuts, edits the keymap, verifies contextual dispatch, warnings and menu hints, and retries after an unreadable replacement",
        run: shortcuts::run,
        native: false,
    },
    Scenario {
        name: EXTERNAL_TERMINAL,
        proves: "opens shells from the Project menu, palette, shortcut and both tree contexts in the correct directory",
        run: external_terminal,
        native: false,
    },
    Scenario {
        name: INSTALLED_APP,
        proves: "launches outside the checkout, browses the nested modules of a crate, opens and closes About, and runs the bundled and separately installed process example commands",
        run: installed_application,
        native: true,
    },
    Scenario {
        name: GIT_REVIEW,
        proves: "opens HEAD and index comparisons, navigates and reverts hunks, undoes the revert, and edits and saves through the ordinary source",
        run: git::git_changes,
        native: true,
    },
    Scenario {
        name: DEBUG_RUST,
        proves: "starts a saved Cargo binary, inspects threads, stack and variables, edits watches and breakpoint rules, evaluates expressions, and controls execution through XTEST",
        run: debug::debug_rust,
        native: true,
    },
    Scenario {
        name: "native-plugin-view",
        proves: "a typed plugin renderer handles pointer, Enter and Space through one control",
        run: native_plugin_view,
        native: false,
    },
    Scenario {
        name: "tree-selection-opens-log",
        proves: "clicking a tree node changes the centre content",
        run: tree_selection_opens_log,
        native: false,
    },
    Scenario {
        name: "tabs-and-panels-switch",
        proves: "document tabs, bottom panels, tab close and tree folders respond to clicks",
        run: tabs_and_panels_switch,
        native: false,
    },
    Scenario {
        name: "menu-by-pointer",
        proves: "menus open, run their command, close on Escape, and occlude what is under them",
        run: menu_by_pointer,
        native: false,
    },
    Scenario {
        name: "toolbar-and-shortcut-run-plugin-command",
        proves: "a command contributed by a bundled plugin changes the Output from toolbar and keyboard",
        run: toolbar_and_shortcut_run_plugin_command,
        native: false,
    },
    Scenario {
        name: "filter-by-keyboard",
        proves: "a shortcut moves focus to the filter and typed text filters the records",
        run: filter_by_keyboard,
        native: false,
    },
    Scenario {
        name: "declarative-package-contributions",
        proves: "menu items and shortcuts from a data-only package drive a module's command",
        run: declarative_package_contributions,
        native: false,
    },
    Scenario {
        name: "record-detail",
        proves: "selecting a table row shows the record in the bottom dock",
        run: record_detail,
        native: false,
    },
    Scenario {
        name: "command-error-is-visible",
        proves: "a failing command reports in the status bar and the Output",
        run: command_error_is_visible,
        native: false,
    },
    Scenario {
        name: "contributed-controls-reach-their-commands",
        proves: "the remaining menu items, toolbar buttons, shortcuts and dock tabs do what they say",
        run: contributed_controls_reach_their_commands,
        native: false,
    },
    Scenario {
        name: "dock-layout-controls",
        proves: "dragging a dock's divider resizes it within its limits; View menu items and shortcuts hide, show and reset the docks",
        run: dock_layout_controls,
        native: false,
    },
    Scenario {
        name: "cargo-configuration-and-test-results",
        proves: "Test Results lists each test with its output and place, which opens; reruns by menu and keyboard keep the tested package; a feature added to Release in the configurations dialog and chosen in the Run menu makes Test pass; a run configuration created, renamed, duplicated and deleted in the dialog passes arguments and a machine-local environment value to Run with Debug pinned; the Run menu and the toolbar selectors switch run and build configurations; Stop keeps finished results and names what is missing",
        run: cargo_configuration_and_test_results,
        native: true,
    },
    Scenario {
        name: "rust-analyzer-diagnostics-and-navigation",
        proves: "rust-analyzer errors are underlined and listed in Problems, and definitions, references and symbols open the right file and place by keyboard, menu and pointer; Alt+Left and Alt+Right return from a definition and a listed result; outdated results are refused; Navigation and Problems chosen for the right dock by keyboard show each location and message and open it",
        run: rust_analyzer_diagnostics_and_navigation,
        native: true,
    },
    Scenario {
        name: PROJECT_TEXT_SEARCH,
        proves: "Find in Projects searches current and all projects, filters text and paths, searches unsaved edits, opens a match with history, and removes results on close",
        run: project_text_search,
        native: true,
    },
    Scenario {
        name: "settings-precedence-and-live-reload",
        proves: "File > Settings… and its shortcut list every setting with value, source and description; the search field filters them; the buttons open the user and project files in the editor, whose saved edits apply at once with project over user over default and limit Find File; an invalid file is rejected with file, key and reason while the last valid value stays; a setting that needs a restart says so; the active project's file follows project switches",
        run: settings_precedence_and_live_reload,
        native: true,
    },
    Scenario {
        name: EDITOR_GROUPS,
        proves: "a tab's context menu, the View menu and their shortcuts split the editor area right and down; files open in the group with the focus from Files and Problems; a click or a shortcut moves the focus, and typing, Go to Line, Find, Files and diagnostics follow it; one unsaved file shown twice shares its text, save state and undo, while each view keeps its caret and scrolling, and the other view stays usable when one closes; the divider and Grow and Shrink Group resize the groups; Close Group, closing a group's last tab and Reset Layout leave one group with every document open",
        run: editor_groups,
        native: false,
    },
];

const ANALYSIS_STATUS: &str = "status.analysis";

/// Element id of the Language Servers tab in the bottom dock.
pub const LANGUAGE_SERVERS_TAB: &str = "dock.bottom.tab.language-server.servers";
/// Element id of the first server in the Language Servers view.
pub const LANGUAGE_SERVER_ROW: &str = "view.language-server.servers.row.0";

/// How long rust-analyzer may take to start for the fixture workspace and
/// to answer. Its first analysis runs `cargo metadata` and loads the
/// standard library, which takes more than a minute on a host busy with the
/// other tests of the suite.
const RUST_ANALYZER_PATIENCE: Duration = Duration::from_secs(180);

/// Waits until the view shows one rust-analyzer at the workspace root with
/// the expected state, document count and restart count.
fn expect_rust_analyzer(ui: &mut Ui<'_>, state: &str, documents: &str, restarts: &str) -> Outcome {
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
const NAVIGATION_ROW: &str = "view.language-server.locations.row.";
/// Prefix of the rows of the Problems view.
const PROBLEM_ROW: &str = "view.projects.problems.row.";

fn rust_analyzer_diagnostics_and_navigation(ui: &mut Ui<'_>) -> Outcome {
    let main = open_workspace_main(ui)?;
    diagnose_and_navigate_rust(ui, &main)
}

/// With the workspace fixture's `app/src/main.rs` open as `main`, waits until
/// rust-analyzer is ready, then:
///
/// - types a module without a file, sees rust-analyzer's error underlined
///   in the editor and listed in Problems, and selects it to move the cursor
///   back to it;
/// - goes to the definition of `greeter::greeting` in the other package with
///   F12 and from the Go menu;
/// - lists references to the unsaved call from the Go menu in the greeter
///   package, and with Shift+F12 in `main.rs`, opening both;
/// - lists document symbols with Ctrl+Shift+O and from the Go menu and opens
///   one, and sees a symbol refused after its file was edited.
pub fn diagnose_and_navigate_rust(ui: &mut Ui<'_>, main: &str) -> Outcome {
    let main_tab = format!("doc.tab.projects.source:{main}");
    ui.click(LANGUAGE_SERVERS_TAB)?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        expect_rust_analyzer(ui, "Ready", "1", "0")
    })?;

    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.type_text("mod missing;")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 1")?;
    ui.allowing(RUST_ANALYZER_PATIENCE, |ui| {
        ui.expect_text_contains("doc.diagnostics", "Error 1:1 unresolved module")
    })?;
    ui.checkpoint("diagnostic-underlined")?;
    ui.click(PROBLEMS_TAB)?;
    let problem = row_where(ui, PROBLEM_ROW, |cells| {
        cells.starts_with("error\tunresolved module")
            && cells.ends_with("app/src/main.rs:1:1\trust-analyzer")
    })?;
    ui.checkpoint("problem-listed")?;
    ui.click(&problem)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    ui.checkpoint("problem-opened")?;

    // `greeting` in `greeter::greeting("RetroWork")`, now on line 3.
    ui.click("doc.source")?;
    ui.press("ctrl-home")?;
    ui.press("down")?;
    ui.press("down")?;
    for _ in 0..29 {
        ui.press("right")?;
    }
    ui.expect_text_contains("doc.position", "Ln 3, Col 30")?;
    let mark = ui.trace_mark()?;
    until_answered(ui, |ui| ui.press("f12"), in_greeter)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.f12"),
            ("command.executed", "language-server.definition"),
        ],
    )?;
    ui.checkpoint("definition-opened")?;

    // Back returns to the call, Forward to the definition again.
    ui.press("alt-left")?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 30")?;
    ui.press("alt-right")?;
    ui.wait_for("the greeter library again", in_greeter)?;

    // From the definition, find the call on its new, unsaved line.
    let call = |cells: &str| {
        cells.starts_with("greeting\treference\t") && cells.ends_with("app/src/main.rs:3:29")
    };
    until_answered(
        ui,
        |ui| choose(ui, "go", "references"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, call),
    )?;
    ui.expect_selected(NAVIGATION_TAB, true)?;
    let reference = row_where(ui, NAVIGATION_ROW, call)?;
    ui.click(&reference)?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;
    ui.checkpoint("unsaved-reference-opened")?;

    let mark = ui.trace_mark()?;
    until_answered(
        ui,
        |ui| ui.press("shift-f12"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, call),
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.shift-f12"),
            ("command.executed", "language-server.references"),
        ],
    )?;
    ui.checkpoint("references-listed")?;
    let declaration = row_where(ui, NAVIGATION_ROW, |cells| {
        cells.ends_with("greeter/src/lib.rs:1:8")
    })?;
    ui.click(&declaration)?;
    ui.wait_for("the greeter library at its declaration", in_greeter)?;
    let reference = row_where(ui, NAVIGATION_ROW, call)?;
    ui.click(&reference)?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;
    // A listed result is a jump too.
    ui.press("alt-left")?;
    ui.wait_for("the greeter library before the result", in_greeter)?;
    ui.press("alt-right")?;
    ui.expect_selected(&main_tab, true)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 29")?;

    until_answered(ui, |ui| choose(ui, "go", "definition"), in_greeter)?;

    // Symbols of the greeter library, then those of `main.rs`.
    let greeting = |cells: &str| cells.starts_with("greeting\tFunction\t");
    until_answered(
        ui,
        |ui| ui.press("ctrl-shift-o"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, greeting),
    )?;
    ui.click(PROBLEMS_TAB)?;
    ui.expect_selected(NAVIGATION_TAB, false)?;
    ui.click(NAVIGATION_TAB)?;
    ui.expect_selected(NAVIGATION_TAB, true)?;
    // An edit to the library makes its listed symbol outdated.
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    ui.type_text("// edited")?;
    let outdated = row_where(ui, NAVIGATION_ROW, |cells| {
        greeting(cells) && cells.ends_with("lib.rs:1 (outdated)")
    })?;
    ui.click(&outdated)?;
    ui.expect_text_contains(
        "status.message",
        "This result does not reflect the current text of lib.rs; run Document Symbols again",
    )?;
    ui.checkpoint("outdated-result-refused")?;

    ui.click(&main_tab)?;
    ui.expect_selected(&main_tab, true)?;
    let main_function = |cells: &str| cells == "main\tFunction\tapp/src/main.rs:2:4";
    until_answered(
        ui,
        |ui| choose(ui, "go", "symbols"),
        |snapshot| has_row(snapshot, NAVIGATION_ROW, main_function),
    )?;
    row_where(ui, NAVIGATION_ROW, |cells| {
        cells == "missing\tModule\tapp/src/main.rs:1:5"
    })?;
    let symbol = row_where(ui, NAVIGATION_ROW, main_function)?;
    ui.click(&symbol)?;
    ui.expect_text_contains("doc.position", "Ln 2, Col 4")?;
    ui.checkpoint("symbol-opened")?;
    read_results_in_the_right_dock(ui)
}

/// Puts Navigation and then Problems in the right dock, which has the width it
/// starts with, and checks that each still shows what its rows are about and
/// opens it. Both end up in the bottom dock again.
fn read_results_in_the_right_dock(ui: &mut Ui<'_>) -> Outcome {
    panes::choose_right_pane_by_keyboard(ui, "language-server.locations", "Navigation")?;
    let symbol = expect_stacked(ui, NAVIGATION_ROW, "app/src/main.rs:1:5")?;
    ui.checkpoint("navigation-on-the-right")?;
    ui.click(&symbol)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 5")?;
    panes::choose_right_pane_by_keyboard(ui, "projects.problems", "Problems")?;
    ui.expect_present(NAVIGATION_TAB)?;
    let problem = expect_stacked(ui, PROBLEM_ROW, "unresolved module")?;
    ui.checkpoint("problems-on-the-right")?;
    ui.click(&problem)?;
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")?;
    panes::choose_right_pane(ui, "none")?;
    ui.expect_absent("dock.right")?;
    ui.expect_present(PROBLEMS_TAB)
}

/// Waits for a row of the table in the right dock whose top cell contains
/// `text` and spans the dock, above the other cells of its row. Returns the
/// row's element id.
fn expect_stacked(ui: &mut Ui<'_>, rows: &str, text: &str) -> Outcome<String> {
    let cells = rows.replace(".row.", ".stacked.");
    let snapshot = ui.wait_for(&format!("{text:?} in a row of stacked cells"), |snapshot| {
        (snapshot.with_prefix(&cells).iter()).any(|cell| cell.label.contains(text))
    })?;
    let top = (snapshot.with_prefix(&cells).into_iter())
        .find(|cell| cell.label.contains(text))
        .expect("the condition found it");
    let id = top.id.replace(".stacked.", ".row.");
    let dock = snapshot.find("dock.right").ok_or("no right dock")?.bounds;
    let row = snapshot.find(&id).ok_or(format!("no `{id}`"))?.bounds;
    if top.bounds.width < dock.width - 20. || row.height < top.bounds.height * 1.4 {
        return Err(format!(
            "{top:?} does not span {dock:?} at the top of {row:?}"
        ));
    }
    Ok(id)
}

const MODULE_LIB: &str = "target:module-tree:lib:module_tree";
const LIB_MODULES: &str = "source-trees/target:module-tree:lib:module_tree";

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

fn expect_module_source(ui: &mut Ui<'_>, file: &str, line: &str, position: &str) -> Outcome {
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
fn place_cursor(ui: &mut Ui<'_>, line: usize, column: usize) -> Outcome {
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
fn in_greeter(snapshot: &UiSnapshot) -> bool {
    snapshot
        .with_prefix("doc.tab.projects.source:")
        .iter()
        .any(|tab| tab.selected && tab.id.ends_with("greeter/src/lib.rs"))
        && snapshot
            .text("doc.position")
            .is_some_and(|text| text.contains("Ln 1, Col 8"))
}

fn has_row(snapshot: &UiSnapshot, prefix: &str, wanted: impl Fn(&str) -> bool) -> bool {
    snapshot
        .with_prefix(prefix)
        .iter()
        .any(|row| row.value.as_deref().is_some_and(&wanted))
}

/// Waits for a row whose tab-separated cells satisfy `wanted`, and returns
/// its element id.
fn row_where(ui: &mut Ui<'_>, prefix: &str, wanted: impl Fn(&str) -> bool) -> Outcome<String> {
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
fn until_answered(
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

/// Element id of the Projects tab in the left dock.
pub const PROJECTS_TAB: &str = "dock.left.tab.projects.tree";
/// Element id of the Files tab in the left dock.
pub const FILES_TAB: &str = "dock.left.tab.projects.files";

/// Element id of a path in the first project's Files tree.
pub fn file_node(path: &str) -> String {
    format!("view.projects.files.node.p1/files/file:{path}")
}

/// Opens Files and discloses the path's directory ancestors as needed.
fn browse_files(ui: &mut Ui<'_>, directory: &str) -> Outcome {
    ui.click(FILES_TAB)?;
    // Files opens the folders of the active source by itself. A click on one
    // of them before that would close it.
    ui.wait_for("Files to show the active source", |snapshot| {
        let selected = |prefix| {
            snapshot
                .with_prefix(prefix)
                .iter()
                .any(|node| node.selected)
        };
        !selected("doc.tab.projects.source:") || selected("view.projects.files.node.")
    })?;
    let ancestors: Vec<_> = Path::new(directory)
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty() && *path != Path::new("."))
        .collect();
    for path in std::iter::once(Path::new(".")).chain(ancestors.into_iter().rev()) {
        let row = file_node(&path.to_string_lossy());
        reveal_project_item(ui, &row)?;
        let snapshot = ui.wait_for("the directory disclosure", |snapshot| {
            snapshot.text(&row).is_some()
        })?;
        if snapshot.text(&row) == Some("collapsed") {
            ui.click(&row)?;
            ui.expect_text(&row, "expanded")?;
        }
    }
    Ok(())
}

/// Element id of the line that shows the state of the current task.
pub const TASK_HEADER: &str = "view.projects.output.header";
/// Element id of the Problems tab in the bottom dock.
pub const PROBLEMS_TAB: &str = "dock.bottom.tab.projects.problems";

/// How long a step that waits for Cargo may take. Fixtures build from
/// scratch in every scenario.
const CARGO_PATIENCE: Duration = Duration::from_secs(600);

/// Element id of `node` in the first project of the Projects tree.
pub fn project_node(node: &str) -> String {
    format!("view.projects.tree.node.p1/{node}")
}

/// Scrolls the Projects tree until the named row can receive pointer input.
pub fn reveal_project_item(ui: &mut Ui<'_>, id: &str) -> Outcome {
    let dock = ui.visible("dock.left")?.bounds;
    for _ in 0..12 {
        let snapshot = ui.wait_for(id, |snapshot| snapshot.find(id).is_some())?;
        let row = snapshot.find(id).expect("the row was found");
        // The edge of a cut-off row can lie under the divider below the tree.
        if (row.visible).is_some_and(|seen| seen.height >= row.bounds.height - 0.5) {
            return Ok(());
        }
        let below = row.bounds.y + row.bounds.height > dock.y + dock.height;
        ui.scroll_at(dock.center(), if below { 1 } else { -1 })?;
    }
    Err(format!("Could not scroll {id} into view"))
}

/// Chooses `fixtures/<name>` in the system picker and waits for the project tree.
fn type_project(ui: &mut Ui<'_>, name: &str, first_unit: &str) -> Outcome {
    ui.choose_folder(Some(&format!("fixtures/{name}")))?;
    let unit = project_node(&format!("unit:{first_unit}"));
    let snapshot = ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(&format!("`{unit}` or an open failure"), |snapshot| {
            snapshot.find(&unit).is_some()
                || snapshot
                    .text("view.projects.tree.empty")
                    .is_some_and(|hint| hint.starts_with("Cannot open"))
        })
    })?;
    match snapshot.find(&unit) {
        Some(_) => Ok(()),
        None => Err(snapshot
            .text("view.projects.tree.empty")
            .unwrap_or_default()
            .to_owned()),
    }
}

/// Waits until some visible Build Output line contains `part`.
fn expect_build_line(ui: &mut Ui<'_>, part: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(
            &format!("a Build Output line containing {part:?}"),
            |snapshot| {
                snapshot
                    .with_prefix(OUTPUT_LINE)
                    .iter()
                    .any(|line| line.label.contains(part))
            },
        )
        .map(drop)
    })
}

/// Prefix of the lines of Build Output.
const OUTPUT_LINE: &str = "view.projects.output.line.";

/// Most wheel turns for a traversal of Build Output.
const MAX_OUTPUT_SCROLLS: usize = 400;

/// With the task stopped, so that Build Output no longer follows new lines,
/// scrolls it back to its first line and then down until a line containing
/// each of `parts` has been seen. A running program's early lines can scroll
/// out of view before a busy host draws the next frame, so they are read
/// once it has stopped.
fn expect_stopped_output(ui: &mut Ui<'_>, parts: &[&str]) -> Outcome {
    let shown = |snapshot: &UiSnapshot| -> Vec<(usize, String)> {
        (snapshot.with_prefix(OUTPUT_LINE).into_iter())
            .filter(|line| line.visible.is_some())
            .filter_map(|line| {
                let index = line.id[OUTPUT_LINE.len()..].parse().ok()?;
                Some((index, line.label.clone()))
            })
            .collect()
    };
    let area = ui.visible("dock.bottom")?;
    let area = area.visible.expect("visible returned it").center();
    let mut snapshot = ui.wait_for("Build Output lines", |snapshot| !shown(snapshot).is_empty())?;
    for _ in 0..MAX_OUTPUT_SCROLLS {
        let first = shown(&snapshot)
            .iter()
            .map(|(index, _)| *index)
            .min()
            .expect("visible output");
        if first == 0 {
            break;
        }
        ui.scroll_at(area, -10)?;
        snapshot = ui.wait_for_up_to(
            Duration::from_secs(5),
            "Build Output to scroll up",
            |snapshot| shown(snapshot).iter().any(|(index, _)| *index < first),
        )?;
    }
    if !shown(&snapshot).iter().any(|(index, _)| *index == 0) {
        return Err("Build Output did not scroll back to its first line".into());
    }

    let mut missing = parts.to_vec();
    for _ in 0..MAX_OUTPUT_SCROLLS {
        let lines = shown(&snapshot);
        missing.retain(|part| !lines.iter().any(|(_, label)| label.contains(part)));
        if missing.is_empty() {
            return Ok(());
        }
        let bottom = lines
            .iter()
            .map(|(index, _)| *index)
            .max()
            .expect("visible output");
        ui.scroll_at(area, 1)?;
        snapshot = ui.wait_for_up_to(
            Duration::from_secs(5),
            &format!("more Build Output while looking for {missing:?}"),
            |snapshot| shown(snapshot).iter().any(|(index, _)| *index > bottom),
        )?;
    }
    Err(format!("Build Output has no line containing {missing:?}"))
}

fn expect_task(ui: &mut Ui<'_>, part: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains(TASK_HEADER, part)
    })
}

/// The id and label of the selected document tab of kind `kind`.
fn selected_document(ui: &mut Ui<'_>, kind: &str) -> Outcome<(String, String)> {
    let prefix = format!("doc.tab.{kind}:");
    let snapshot = ui.wait_for(&format!("a selected `{kind}` document"), |snapshot| {
        snapshot
            .with_prefix(&prefix)
            .iter()
            .any(|tab| tab.selected && !tab.id.ends_with(".close"))
    })?;
    let tab = snapshot
        .with_prefix(&prefix)
        .into_iter()
        .find(|tab| tab.selected && !tab.id.ends_with(".close"))
        .expect("the condition found it");
    Ok((tab.id.clone(), tab.label.clone()))
}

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
fn type_query(ui: &mut Ui<'_>, query: &str) -> Outcome {
    ui.press("ctrl-a")?;
    ui.type_text(query)
}

/// Moves the cursor with Ctrl+G and checks the status line names `place`.
fn go_to(ui: &mut Ui<'_>, typed: &str, place: &str, line: &str) -> Outcome {
    go_to_position(ui, typed, place)?;
    ui.expect_text("doc.source", line)
}

fn go_to_position(ui: &mut Ui<'_>, typed: &str, place: &str) -> Outcome {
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
    ui.expect_text("doc.find.count", "1/2")?;
    ui.expect_text("doc.selection", "green")?;
    ui.checkpoint("regular-expression-found")?;
    type_query(ui, "(open")?;
    ui.expect_text_contains("doc.find.message", "Invalid regular expression")?;
    ui.expect_text("doc.find.count", "0/0")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.checkpoint("invalid-expression-reported")?;

    // Edit > Replace and Replace All edit the document.
    ui.press("escape")?;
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
    ui.expect_text("doc.find.count", "0/0")?;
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

    // Edit > Go to Line refuses places outside the document.
    ui.click("menu.edit")?;
    ui.click("menu.edit.go-to-line")?;
    ui.expect_focused("doc.goto.line")?;
    ui.type_text("99")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.goto.message", "Line 99 is outside the document")?;
    type_query(ui, "2:99")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.goto.message", "Column 99 is outside line 2")?;
    type_query(ui, "two")?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.goto.message", "Enter a line number")?;
    ui.checkpoint("go-to-line-refused")?;
    ui.click("doc.goto.line")?;
    type_query(ui, "3:7")?;
    ui.click("doc.goto.go")?;
    ui.expect_absent("doc.goto.line")?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 7")?;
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

/// Element id of the palette's search field.
pub const PALETTE_QUERY: &str = "palette.query";
/// Element id of the palette's count of matching commands.
const PALETTE_COUNT: &str = "palette.count";
/// Element id of View > Command Palette….
const PALETTE_MENU_ITEM: &str = "menu.view.command-palette";

/// Element id of the palette entry `id`.
fn palette_item(id: &str) -> String {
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
fn search_palette(ui: &mut Ui<'_>, query: &str) -> Outcome {
    ui.press("ctrl-shift-p")?;
    ui.expect_focused(PALETTE_QUERY)?;
    ui.type_text(query)?;
    ui.expect_text(PALETTE_QUERY, query)
}

/// Waits until the highlighted first match is entry `id`, shown as `path`
/// with the shortcut `chord`, empty for none.
fn expect_first_match(ui: &mut Ui<'_>, id: &str, path: &str, chord: &str) -> Outcome {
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

/// Selects everything to read the source's text, then returns to its start.
pub fn expect_document(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.press("ctrl-a")?;
    ui.expect_text("doc.selection", text)?;
    ui.press("ctrl-home")
}

fn expect_active_source(ui: &mut Ui<'_>, path: &str) -> Outcome {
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
fn expect_line(ui: &mut Ui<'_>, number: usize, text: &str) -> Outcome {
    ui.expect_text("doc.source", text)?;
    ui.expect_text_contains("doc.position", &format!("Ln {number}, "))
}

/// Indent, Outdent and Toggle Comment on the second line of the four lines,
/// by menu and by shortcut.
pub fn indent_and_comment_lines(ui: &mut Ui<'_>) -> Outcome {
    expect_document(ui, &LINE_TEXT.join("\n"))?;
    ui.press("down")?;
    choose_edit(ui, "indent")?;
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
    choose_edit(ui, "outdent")?;
    expect_line(ui, 2, "// beta")?;
    ui.checkpoint("indented-and-commented")
}

/// Move Line Down and Up by shortcut and menu, from the commented second line
/// to the bottom and back, which the last line refuses.
pub fn move_lines(ui: &mut Ui<'_>) -> Outcome {
    ui.press("alt-shift-down")?;
    expect_line(ui, 3, "// beta")?;
    choose_edit(ui, "move-line-down")?;
    expect_line(ui, 4, "// beta")?;
    ui.press("alt-shift-down")?;
    ui.expect_text_contains("status.message", "Already at the last line")?;
    expect_line(ui, 4, "// beta")?;
    ui.press("alt-shift-up")?;
    expect_line(ui, 3, "// beta")?;
    choose_edit(ui, "move-line-up")?;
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
    choose_edit(ui, "duplicate-line")?;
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
    choose_edit(ui, "delete-line")?;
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

/// Element id of the File > Recent Projects item; its entries add `.<n>`.
pub const RECENT_PROJECTS: &str = "menu.file.recent-projects";

/// Opens `fixtures/<directory>` with Ctrl+O and the system picker and waits
/// until the status says the project named `name` opened.
pub fn open_project(ui: &mut Ui<'_>, directory: &str, name: &str) -> Outcome {
    ui.press("ctrl-o")?;
    ui.choose_folder(Some(&format!("fixtures/{directory}")))?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains("status.message", &format!("Opened {name} ("))
    })
}

/// Chooses the File > Recent Projects entry of `fixtures/<directory>` by
/// pointer, checks that the click reached the command, and waits until the
/// status contains `status`.
pub fn reopen_recent(ui: &mut Ui<'_>, directory: &str, status: &str) -> Outcome {
    ui.click("menu.file")?;
    let suffix = format!("/fixtures/{directory}");
    let entries = format!("{RECENT_PROJECTS}.");
    let snapshot = ui.wait_for(
        &format!("a Recent Projects entry for {directory}"),
        |snapshot| {
            (snapshot.with_prefix(&entries).iter()).any(|entry| entry.label.ends_with(&suffix))
        },
    )?;
    let entry = (snapshot.with_prefix(&entries).into_iter())
        .find(|entry| entry.label.ends_with(&suffix))
        .map(|entry| entry.id.clone())
        .expect("the condition found it");
    let mark = ui.trace_mark()?;
    ui.click(&entry)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", RECENT_PROJECTS),
            ("command.executed", "projects.open-recent"),
        ],
    )?;
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.expect_text_contains("status.message", status)
    })
}

/// The ids of the source document tabs from left to right.
pub fn source_tabs(ui: &mut Ui<'_>) -> Outcome<Vec<String>> {
    const PREFIX: &str = "doc.tab.projects.source:";
    let snapshot = ui.wait_for("a drawn window", |_| true)?;
    let mut tabs: Vec<_> = (snapshot.with_prefix(PREFIX).into_iter())
        .filter(|tab| !tab.id.ends_with(".close"))
        .collect();
    tabs.sort_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x));
    Ok(tabs.into_iter().map(|tab| tab.id.clone()).collect())
}

/// Replaces the text of the active source document by typing `text`.
pub fn replace_source_text(ui: &mut Ui<'_>, text: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.expect_text("doc.source", text)?;
    ui.expect_text("doc.save-state", "Modified")
}

/// Element id of the recovery dialog's Restore button.
pub const RECOVERY_RESTORE: &str = "dialog.recovery.restore";
/// Element id of the recovery dialog's Discard button.
pub const RECOVERY_DISCARD: &str = "dialog.recovery.discard";

/// Answers the recovery dialog after checking that it lists only `resource`.
/// A `dialog.` id is clicked; anything else is pressed as a key chord. The
/// trace must show that input reaching the dialog and the platform's answer.
fn answer_recovery(ui: &mut Ui<'_>, resource: &str, control: &str, restore: bool) -> Outcome {
    ui.expect_count("dialog.recovery.document.", 1)?;
    ui.expect_text("dialog.recovery.document.0", resource)?;
    ui.checkpoint("recovery-offered")?;
    let mark = ui.trace_mark()?;
    let input = if control.starts_with("dialog.") {
        ui.click(control)?;
        ("ui.mouse_down", "")
    } else {
        ui.press(control)?;
        ("ui.key_down", control)
    };
    ui.expect_absent(RECOVERY_RESTORE)?;
    let (closed, answered) = if restore {
        ("recovery.restore", "recovery.restored")
    } else {
        ("recovery.discard", "recovery.discarded")
    };
    ui.expect_trace(
        mark,
        &[input, ("dialog.closed", closed), (answered, "1 documents")],
    )
}

/// Restores the changes an interrupted session left for the source file
/// `resource` through `control`, then checks that the file's own tab shows
/// `text` with the save state `state`.
pub fn restore_recovered_source(
    ui: &mut Ui<'_>,
    resource: &str,
    control: &str,
    text: &str,
    state: &str,
) -> Outcome {
    answer_recovery(ui, resource, control, true)?;
    ui.expect_selected(&format!("doc.tab.projects.source:{resource}"), true)?;
    if text.contains('\n') {
        ui.click("doc.source")?;
        expect_document(ui, text)?;
    } else {
        ui.expect_text("doc.source", text)?;
    }
    ui.expect_text("doc.save-state", state)?;
    ui.checkpoint("recovery-restored")
}

/// Discards the changes an interrupted session left for `resource` with the
/// dialog's Discard button.
pub fn discard_recovered_source(ui: &mut Ui<'_>, resource: &str) -> Outcome {
    answer_recovery(ui, resource, RECOVERY_DISCARD, false)?;
    ui.expect_text("status.message", "Discarded unsaved changes to 1 documents")?;
    ui.checkpoint("recovery-discarded")
}

/// Element id of the Build Configuration selector on the toolbar.
pub const BUILD_SELECTOR: &str = "toolbar.projects.build-configuration";
/// Element id of the Run Configuration selector on the toolbar.
pub const RUN_SELECTOR: &str = "toolbar.projects.run-configuration";
/// Element id of the Test Results tab in the bottom dock.
pub const TEST_RESULTS_TAB: &str = "dock.bottom.tab.projects.tests";
/// Element id of the field above the configurations dialog's items.
const CONFIGURATION_INPUT: &str = "view.projects.configurations.input";
/// Element id of the button that closes the configurations dialog.
const CONFIGURATIONS_CLOSE: &str = "dialog.projects.configurations.close";
/// Element id of the summary line of Test Results.
const TEST_RUN: &str = "view.projects.tests.node.run";
const TEST_ITEM: &str = "view.projects.tests.node.";

const SAVE_LAUNCH_CONFIRM: &str = "dialog.save-before-launch.confirm";

fn configuration_item(item: &str) -> String {
    format!("view.projects.configurations.node.{item}")
}

/// Waits until the label of tree item `id` starts with `part`, allowing for
/// Cargo to build.
fn expect_label(ui: &mut Ui<'_>, id: &str, part: &str) -> Outcome {
    ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(&format!("`{id}` to start with {part:?}"), |snapshot| {
            snapshot
                .find(id)
                .is_some_and(|node| node.label.starts_with(part))
        })
        .map(drop)
    })
}

/// Waits for a Test Results item labelled `label` and returns its id.
fn test_item(ui: &mut Ui<'_>, label: &str) -> Outcome<String> {
    let snapshot = ui.allowing(CARGO_PATIENCE, |ui| {
        ui.wait_for(&format!("a Test Results item {label:?}"), |snapshot| {
            (snapshot.with_prefix(TEST_ITEM).iter()).any(|item| item.label == label)
        })
    })?;
    Ok((snapshot.with_prefix(TEST_ITEM).into_iter())
        .find(|item| item.label == label)
        .expect("the condition found it")
        .id
        .clone())
}

/// Selects configurations dialog item `item`, types `text` into the field
/// above the items, and waits until item `shown` reads `label`.
fn type_configuration(
    ui: &mut Ui<'_>,
    item: &str,
    text: &str,
    (shown, label): (&str, &str),
) -> Outcome {
    submit_configuration(ui, item, text)?;
    expect_label(ui, &configuration_item(shown), label)
}

/// Submits an edit through the dialog without waiting for it to be saved.
fn submit_configuration(ui: &mut Ui<'_>, item: &str, text: &str) -> Outcome {
    ui.click(&configuration_item(item))?;
    ui.expect_selected(&configuration_item(item), true)?;
    ui.click(CONFIGURATION_INPUT)?;
    ui.expect_focused(CONFIGURATION_INPUT)?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.press("enter")
}

/// Selects dialog item `other` and waits until the field above the items is
/// empty and no element shows `value`, a machine-local value just entered.
fn expect_value_hidden(ui: &mut Ui<'_>, other: &str, value: &str) -> Outcome {
    ui.click(&configuration_item(other))?;
    ui.expect_selected(&configuration_item(other), true)?;
    ui.expect_text(CONFIGURATION_INPUT, "")?;
    ui.wait_for(&format!("no element showing {value:?}"), |snapshot| {
        !(snapshot.nodes.iter()).any(|node| {
            node.label.contains(value)
                || node
                    .value
                    .as_deref()
                    .is_some_and(|text| text.contains(value))
        })
    })
    .map(drop)
}

/// Opens toolbar selector `selector` with the pointer, picks its choice
/// `choice`, and waits until the selector shows `label`.
fn pick(ui: &mut Ui<'_>, selector: &str, choice: &str, label: &str) -> Outcome {
    let item = format!("{selector}.{choice}");
    ui.click(selector)?;
    let mark = ui.trace_mark()?;
    ui.click(&item)?;
    ui.expect_absent(&item)?;
    ui.expect_text(selector, label)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", selector), ("configuration.selected", label)],
    )
}

/// Closes the configurations dialog with its Close button.
fn close_configurations(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(CONFIGURATIONS_CLOSE)?;
    ui.expect_absent(CONFIGURATIONS_CLOSE)?;
    ui.expect_trace(mark, &[("view.closed", "projects.configurations")])
}

fn cargo_configuration_and_test_results(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-o")?;
    type_project(ui, "workspace", "app")?;
    configure_cargo_and_inspect_tests(ui)
}

/// With the `workspace` fixture open as the only project, inspects each
/// test in Test Results and configures Cargo actions with build and run
/// configurations through the toolbar selectors, the Run menu and the
/// configurations dialog.
pub fn configure_cargo_and_inspect_tests(ui: &mut Ui<'_>) -> Outcome {
    // Every Cargo project starts with Debug; Run runs the selected target.
    ui.expect_text(BUILD_SELECTOR, "Debug")?;
    ui.expect_text(RUN_SELECTOR, "Selection: workspace")?;
    ui.checkpoint("configurations")?;

    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:checks"))?;
    ui.expect_selected(&project_node("unit:checks"), true)?;
    ui.press("alt-f6")?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    expect_label(
        ui,
        TEST_RUN,
        "Test checks: failed (exit code 101); 1 passed, 1 failed, 0 ignored",
    )?;
    test_item(ui, "passed  tests::answer_is_positive")?;
    let failed = test_item(
        ui,
        "FAILED  tests::answer_is_forty_two  checks/src/lib.rs:14:9",
    )?;
    test_item(ui, "assertion `left == right` failed")?;
    ui.checkpoint("test-failed")?;

    // The failure's place opens in the editor.
    ui.double_click(&format!("{failed}:location"))?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "lib.rs" {
        return Err(format!("expected lib.rs to open, got {title:?}"));
    }
    ui.expect_text_contains("doc.position", "Ln 14, Col 9")?;
    ui.checkpoint("failure-opened")?;

    // Rerunning stays in the tested package although Projects selects
    // another, and runs only the failure's target.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:app"))?;
    ui.expect_selected(&project_node("unit:app"), true)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-failed-tests")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: failed (exit code 101); 0 passed, 1 failed",
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.rerun-failed-tests"),
            ("command.executed", "projects.rerun-failed-tests"),
            (
                "task.started",
                "cargo test -p checks --lib --profile=dev --message-format=json --color never -- tests::answer_is_forty_two --exact",
            ),
            ("task.finished", "Test lib checks: failed (exit code 101)"),
        ],
    )?;
    ui.click(TEST_RESULTS_TAB)?;
    ui.expect_selected(TEST_RESULTS_TAB, true)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-shift-f6"),
            ("command.executed", "projects.rerun-failed-tests"),
            ("task.started", "-- tests::answer_is_forty_two --exact"),
            ("task.finished", "Test lib checks: failed (exit code 101)"),
        ],
    )?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: failed (exit code 101); 0 passed, 1 failed",
    )?;
    ui.checkpoint("failed-test-rerun")?;

    // The dialog adds the feature that fixes the test to Release.
    let mark = ui.trace_mark()?;
    ui.press("alt-shift-f10")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "alt-shift-f10"),
            ("command.executed", "projects.edit-configurations"),
            ("dialog.opened", "projects.configurations"),
        ],
    )?;
    expect_label(ui, &configuration_item("b/Debug"), "Debug (active)")?;
    ui.click(&configuration_item("b/Release"))?;
    ui.click(&configuration_item("b/Release/set/features"))?;
    ui.double_click(&configuration_item("b/Release/set/features/0"))?;
    expect_label(
        ui,
        &configuration_item("b/Release/set/features/0"),
        "[x] checks/fixed",
    )?;
    expect_label(
        ui,
        &configuration_item("b/Release/set/features"),
        "Features: checks/fixed  [shared]",
    )?;
    ui.checkpoint("configured")?;
    ui.click(&configuration_item("b/Release/set/features"))?;
    ui.click(&configuration_item("b/Release"))?;
    ui.expect_absent(&configuration_item("b/Release/set/features"))?;
    close_configurations(ui)?;

    // The Run menu makes Release active; Test uses it.
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.expect_text("menu.run.build-configuration", "Debug")?;
    ui.expect_present("menu.run.run-configuration.selected-target")?;
    ui.checkpoint("run-menu-choices")?;
    ui.click("menu.run.build-configuration.Release")?;
    ui.expect_text(BUILD_SELECTOR, "Release")?;
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:checks"))?;
    ui.click("toolbar.projects.test")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test checks: succeeded; 2 passed, 0 failed, 0 ignored",
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.build-configuration"),
            ("configuration.selected", "Build configuration: Release"),
            ("ui.activate", "toolbar.projects.test"),
            (
                "task.started",
                "cargo test -p checks --release --features=checks/fixed --message-format=json --color never",
            ),
        ],
    )?;
    ui.checkpoint("configured-tests-passed")?;

    // Rerun Tests by keyboard runs only the selected test.
    let passed = test_item(ui, "passed  tests::answer_is_positive")?;
    ui.click(&passed)?;
    ui.expect_selected(&passed, true)?;
    let mark = ui.trace_mark()?;
    ui.press("shift-f6")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "shift-f6"),
            ("command.executed", "projects.rerun-tests"),
            (
                "task.started",
                "--lib --release --features=checks/fixed --message-format=json --color never -- tests::answer_is_positive --exact",
            ),
            ("task.finished", "Test lib checks: succeeded"),
        ],
    )?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: succeeded; 1 passed, 0 failed, 0 ignored",
    )?;

    // With the summary selected, Rerun Tests repeats the whole last run.
    ui.click(TEST_RUN)?;
    ui.expect_selected(TEST_RUN, true)?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.rerun-tests")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.rerun-tests"),
            ("command.executed", "projects.rerun-tests"),
            (
                "task.started",
                "--lib --release --features=checks/fixed --message-format=json --color never -- tests::answer_is_positive --exact",
            ),
            ("task.finished", "Test lib checks: succeeded"),
        ],
    )?;
    expect_label(
        ui,
        TEST_RUN,
        "Test lib checks: succeeded; 1 passed, 0 failed, 0 ignored",
    )?;

    // A run configuration of the selected target passes program arguments
    // and an environment value of this machine, with Debug pinned.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("target:slow:bin:slow"))?;
    ui.expect_selected(&project_node("target:slow:bin:slow"), true)?;
    ui.click("menu.run")?;
    ui.click("menu.run.edit-configurations")?;
    ui.double_click(&configuration_item("r-new"))?;
    expect_label(ui, &configuration_item("r/slow"), "slow")?;
    ui.click(&configuration_item("r/slow"))?;
    let mark = ui.trace_mark()?;
    submit_configuration(ui, "r/slow/arguments", "--greeting \"two words\"")?;
    let environment = configuration_item("r/slow/local-env");
    ui.click(&environment)?;
    ui.expect_selected(&environment, true)?;
    ui.click(CONFIGURATION_INPUT)?;
    ui.press("end")?;
    ui.expect_trace(mark, &[("ui.key_down", "enter"), ("ui.key_down", "end")])?;
    ui.checkpoint("argument-input")?;
    expect_label(
        ui,
        &configuration_item("r/slow/arguments"),
        "Arguments: --greeting 'two words'  [shared]",
    )?;
    type_configuration(
        ui,
        "r/slow/local-env",
        "SLOW_GREETING=hello",
        (
            "r/slow/local-env",
            "Environment on this machine: SLOW_GREETING (values hidden)  [this machine]",
        ),
    )?;
    expect_value_hidden(ui, "r/slow/arguments", "SLOW_GREETING=hello")?;
    ui.click(&configuration_item("r/slow/build"))?;
    ui.double_click(&configuration_item("r/slow/build/0"))?;
    expect_label(
        ui,
        &configuration_item("r/slow/build"),
        "Build configuration: Debug  [shared]",
    )?;
    ui.click(&configuration_item("r/slow/build"))?;
    ui.double_click(&configuration_item("r/slow/use"))?;
    expect_label(ui, &configuration_item("r/slow"), "slow (active)")?;
    ui.checkpoint("run-configuration")?;
    close_configurations(ui)?;
    ui.expect_text(RUN_SELECTOR, "slow")?;

    // Run launches the run configuration whatever Projects selects.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:app"))?;
    ui.press("f6")?;
    // The program prints what it was given before its first tick.
    expect_build_line(ui, "tick ")?;
    ui.press("ctrl-f2")?;
    expect_task(ui, "Run bin slow: cancelled")?;
    expect_stopped_output(
        ui,
        &[
            "Configuration: Debug (run configuration slow)",
            "SLOW_GREETING=<value on this machine>",
            "cargo run -p slow --bin slow --profile=dev --message-format=json --color never -- --greeting 'two words'",
            "arguments: --greeting | two words",
            "greeting: hello",
        ],
    )?;
    ui.checkpoint("arguments-reached-program")?;

    // The dialog renames, duplicates and deletes run configurations.
    ui.press("alt-shift-f10")?;
    type_configuration(
        ui,
        "r/slow/name",
        "Slow greeting",
        ("r/Slow greeting", "Slow greeting (active)"),
    )?;
    ui.click(&configuration_item("r/Slow greeting"))?;
    ui.double_click(&configuration_item("r/Slow greeting/duplicate"))?;
    expect_label(
        ui,
        &configuration_item("r/Slow greeting copy"),
        "Slow greeting copy",
    )?;
    ui.click(&configuration_item("r/Slow greeting"))?;
    ui.click(&configuration_item("r/Slow greeting copy"))?;
    ui.double_click(&configuration_item("r/Slow greeting copy/delete"))?;
    ui.expect_absent(&configuration_item("r/Slow greeting copy"))?;
    ui.checkpoint("renamed-duplicated-deleted")?;
    close_configurations(ui)?;
    ui.expect_text(RUN_SELECTOR, "Slow greeting")?;

    // The Run menu and the toolbar selectors switch run configurations; the
    // build selector goes back to Debug.
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.expect_text("menu.run.run-configuration", "Slow greeting")?;
    ui.click("menu.run.run-configuration.selected-target")?;
    ui.expect_text(RUN_SELECTOR, "Selection: app (workspace)")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.run.run-configuration"),
            (
                "configuration.selected",
                "Run configuration follows the selection: app (workspace)",
            ),
        ],
    )?;
    pick(ui, RUN_SELECTOR, "Slow greeting", "Slow greeting")?;
    ui.click(RUN_SELECTOR)?;
    ui.click(&format!("{RUN_SELECTOR}.selected-target"))?;
    ui.expect_text(RUN_SELECTOR, "Selection: app (workspace)")?;
    pick(ui, BUILD_SELECTOR, "Debug", "Debug")?;

    // Stopping a test run keeps finished results and names what is missing.
    ui.click(PROJECTS_TAB)?;
    ui.click(&project_node("unit:slow"))?;
    ui.expect_selected(&project_node("unit:slow"), true)?;
    ui.press("alt-f6")?;
    test_item(ui, "passed  finishes_quickly")?;
    ui.click("toolbar.projects.stop")?;
    expect_label(
        ui,
        TEST_RUN,
        "Test slow: stopped; 1 passed, 0 failed, 0 ignored",
    )?;
    test_item(
        ui,
        "tests/waits.rs (waits): 1 passed, 0 failed, 0 ignored (2 announced, 1 finished)",
    )?;
    ui.checkpoint("test-run-stopped")
}

/// The scenario called `name`.
pub fn find(name: &str) -> Option<&'static Scenario> {
    SCENARIOS.iter().find(|scenario| scenario.name == name)
}

/// Opens `auth.log` and waits until it is shown.
fn open_auth(ui: &mut Ui<'_>) -> Outcome {
    ui.click(SOURCE_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("doc.summary", "12 records")
}

fn tree_selection_opens_log(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text(
        "doc.empty",
        "No document is open. Open one from Sources, Projects or Files.",
    )?;
    ui.expect_absent(TAB_AUTH)?;
    ui.checkpoint("start")?;

    let mark = ui.trace_mark()?;
    ui.click(SOURCE_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_selected(SOURCE_AUTH, true)?;
    ui.expect_absent("doc.empty")?;
    ui.expect_text("doc.summary", "12 records")?;
    let snapshot = ui.expect_count("doc.row.", 12)?;
    let first = snapshot.text("doc.row.0").unwrap_or_default();
    if !first.ends_with("INFO\tauth.session\tuser 42 signed in") {
        return Err(format!("unexpected first row: {first:?}"));
    }
    ui.expect_text("status.message", "Opened auth.log (12 records)")?;
    // The document appeared because of pointer input, in that order.
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("document.opened", "logs.source:auth"),
        ],
    )?;
    ui.checkpoint("auth-open")?;

    ui.click(SOURCE_KERNEL)?;
    ui.expect_selected(TAB_KERNEL, true)?;
    ui.expect_selected(TAB_AUTH, false)?;
    ui.expect_selected(SOURCE_AUTH, false)?;
    ui.expect_text("doc.summary", "8 records")?;
    ui.expect_count("doc.row.", 8)?;
    ui.checkpoint("kernel-open")
}

fn tabs_and_panels_switch(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(SOURCE_API)?;
    ui.expect_selected(TAB_API, true)?;
    ui.expect_text("doc.summary", "15 records")?;

    ui.click(TAB_AUTH)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_selected(TAB_API, false)?;
    ui.expect_text("doc.summary", "12 records")?;
    ui.expect_text_contains("doc.row.0", "user 42 signed in")?;

    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_output_contains("Opened api.log (15 records)")?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_STATISTICS, true)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    ui.expect_text("view.logstats.statistics.prop.shown", "12 of 12")?;
    ui.expect_text("view.logstats.statistics.prop.error", "3")?;
    ui.expect_absent("view.output.line.0")?;
    ui.checkpoint("statistics-panel")?;
    // The panel follows the active document.
    ui.click(TAB_API)?;
    ui.expect_text("view.logstats.statistics.prop.shown", "15 of 15")?;
    ui.click(BOTTOM_RECORD)?;
    ui.expect_present("view.logs.record.empty")?;

    // Closing a tab activates its neighbour.
    ui.click("doc.tab.logs.source:api.close")?;
    ui.expect_absent(TAB_API)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("doc.summary", "12 records")?;

    // Tree folders collapse and expand.
    ui.click("view.logs.sources.node.group:system")?;
    ui.expect_absent(SOURCE_KERNEL)?;
    ui.expect_text("view.logs.sources.node.group:system", "collapsed")?;
    ui.click("view.logs.sources.node.group:system")?;
    ui.expect_present(SOURCE_KERNEL)?;
    ui.checkpoint("end")
}

fn menu_by_pointer(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_absent("menu.help.list-modules")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.help")?;
    ui.expect_selected("menu.help", true)?;
    ui.expect_present("menu.help.list-modules")?;
    ui.checkpoint("menu-open")?;
    ui.click("menu.help.list-modules")?;
    ui.expect_absent("menu.help.list-modules")?;
    ui.expect_selected("menu.help", false)?;
    ui.expect_output_contains("retrowork.logs 0.1.0 [bundled] active")?;
    ui.expect_output_contains("sample.workspace 0.1.0 [declarative] active")?;
    ui.expect_text_contains("status.message", "Listed ")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.mouse_down", ""),
            ("command.executed", "workbench.list-modules"),
        ],
    )?;
    ui.checkpoint("modules-listed")?;

    // Escape closes an open menu without running anything.
    let mark = ui.trace_mark()?;
    ui.click("menu.file")?;
    ui.expect_present("menu.file.exit")?;
    ui.press("escape")?;
    ui.expect_absent("menu.file.exit")?;
    ui.expect_no_trace(mark, "command.executed")?;

    // An open menu covers the toolbar: a click at a toolbar button's position
    // must close the menu and must not run the button's command. This only
    // holds if clicks go through real hit testing.
    // (Reload is the leftmost button, well clear of the Help popup itself;
    // had it run, it would fail visibly because no log is open.)
    let button = ui.visible("toolbar.logs.reload")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.help")?;
    ui.expect_present("menu.help.list-modules")?;
    let (x, y) = button.visible.expect("the button is visible").center();
    ui.click_at(x, y)?;
    ui.expect_absent("menu.help.list-modules")?;
    ui.expect_no_trace(mark, "command.executed")?;
    ui.expect_no_trace(mark, "command.failed")?;
    // With the menu closed the same position does reach the button.
    ui.click_at(x, y)?;
    ui.expect_trace(mark, &[("command.failed", "logs.reload")])
}

fn toolbar_and_shortcut_run_plugin_command(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_STATISTICS, true)?;

    let mark = ui.trace_mark()?;
    ui.click("toolbar.logstats.summarize")?;
    // The command brings the Output panel forward and writes to it.
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;
    ui.expect_output_contains("Levels: ERROR 3, WARN 2, INFO 6, DEBUG 1")?;
    ui.expect_output_contains("auth.session: 6")?;
    ui.expect_text("status.message", "Summarized 12 records of auth.log")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("command.executed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("summary-by-toolbar")?;

    // Keyboard: clear the Output, then summarize again with the shortcut.
    let mark = ui.trace_mark()?;
    ui.press("ctrl-l")?;
    ui.expect_present("view.output.empty")?;
    ui.expect_text("status.message", "Output cleared")?;
    ui.press("ctrl-shift-m")?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-l"),
            ("command.executed", "output.clear"),
            ("ui.key_down", "ctrl-shift-m"),
            ("command.executed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("summary-by-shortcut")
}

fn filter_by_keyboard(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.click(BOTTOM_STATISTICS)?;

    ui.press("ctrl-f")?;
    ui.expect_focused("doc.filter")?;
    ui.type_text("level:error")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    let snapshot = ui.expect_count("doc.row.", 3)?;
    for row in snapshot.with_prefix("doc.row.") {
        let cells = row.value.as_deref().unwrap_or_default();
        if !cells.contains("\tERROR\t") {
            return Err(format!("row {} is not an error: {cells:?}", row.id));
        }
    }
    // Another plugin's view sees the same filtered records.
    ui.expect_text("view.logstats.statistics.prop.shown", "3 of 12")?;
    ui.checkpoint("errors-only")?;

    // Typing continues where the caret is.
    ui.type_text(" db")?;
    ui.expect_text("doc.filter", "level:error db")?;
    ui.expect_text("doc.summary", "2 of 12 records")?;
    ui.expect_count("doc.row.", 2)?;

    // Backspace edits the field like any text field.
    ui.press("backspace")?;
    ui.press("backspace")?;
    ui.press("backspace")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;

    // A shortcut clears the filter while the field has focus.
    ui.press("ctrl-alt-f")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;
    ui.expect_count("doc.row.", 12)?;

    // A malformed query shows nothing and says why.
    ui.press("ctrl-f")?;
    ui.type_text("level:eror")?;
    ui.expect_text_contains("doc.summary", "Filter problem: unknown level `eror`")?;
    ui.expect_count("doc.row.", 0)?;
    ui.expect_present("doc.empty")?;
    ui.checkpoint("filter-problem")
}

fn declarative_package_contributions(ui: &mut Ui<'_>) -> Outcome {
    ui.click(SOURCE_API)?;
    ui.expect_text("doc.summary", "15 records")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.filters")?;
    ui.expect_present("menu.filters.errors-only")?;
    ui.checkpoint("filters-menu")?;
    ui.click("menu.filters.errors-only")?;
    ui.expect_text("doc.filter", "level:error")?;
    ui.expect_text("doc.summary", "2 of 15 records")?;
    ui.expect_count("doc.row.", 2)?;
    ui.expect_trace(mark, &[("command.executed", "logs.filter.set")])?;

    ui.press("ctrl-2")?;
    ui.expect_text("doc.filter", "level:warn level:error")?;
    ui.expect_text("doc.summary", "4 of 15 records")?;
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "2 of 15 records")?;
    ui.checkpoint("end")
}

fn record_detail(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click("doc.row.4")?;
    ui.expect_selected("doc.row.4", true)?;
    ui.expect_selected(BOTTOM_RECORD, true)?;
    ui.expect_text("view.logs.record.prop.level", "ERROR")?;
    ui.expect_text("view.logs.record.prop.component", "auth.db")?;
    ui.expect_text(
        "view.logs.record.prop.message",
        "connection refused (attempt 1)",
    )?;
    ui.checkpoint("row-selected")?;

    ui.click("doc.row.0")?;
    ui.expect_selected("doc.row.4", false)?;
    ui.expect_text("view.logs.record.prop.message", "user 42 signed in")?;

    // A selection that the filter removes is dropped, not left dangling.
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    ui.expect_present("view.logs.record.empty")
}

fn command_error_is_visible(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-shift-m")?;
    let message =
        "Command `logstats.summarize` failed: no log is open; select one in Sources first";
    ui.expect_text("status.message", message)?;
    ui.expect_output_contains(message)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-shift-m"),
            ("command.failed", "logstats.summarize"),
        ],
    )?;
    ui.checkpoint("error-shown")
}

/// Clicks item `item` of menu `menu`.
fn choose(ui: &mut Ui<'_>, menu: &str, item: &str) -> Outcome {
    ui.click(&format!("menu.{menu}"))?;
    ui.click(&format!("menu.{menu}.{item}"))?;
    ui.expect_absent(&format!("menu.{menu}.{item}"))
}

/// Covers the contributed controls the workflow scenarios above do not
/// touch. The end-to-end runner fails when a control is operated by no
/// scenario, so a new menu item, button, shortcut or panel needs a line here
/// or in a workflow scenario, with an assertion on what it visibly does.
fn contributed_controls_reach_their_commands(ui: &mut Ui<'_>) -> Outcome {
    ui.click("dock.left.tab.logs.sources")?;
    ui.expect_selected("dock.left.tab.logs.sources", true)?;
    open_auth(ui)?;

    // View > Focus Filter, then the three ways to change or clear a filter.
    choose(ui, "view", "focus-filter")?;
    ui.expect_focused("doc.filter")?;
    ui.type_text("token")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;
    choose(ui, "filters", "clear")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;
    choose(ui, "filters", "warnings-and-errors")?;
    ui.expect_text("doc.filter", "level:warn level:error")?;
    ui.expect_text("doc.summary", "5 of 12 records")?;
    ui.click("toolbar.logs.clear-filter")?;
    ui.expect_text("doc.filter", "")?;
    ui.expect_text("doc.summary", "12 records")?;

    // Reload from the menu and with F5; each reports in the Output.
    choose(ui, "view", "clear-output")?;
    ui.expect_present("view.output.empty")?;
    choose(ui, "view", "reload-log")?;
    ui.expect_text("status.message", "Reloaded auth.log (12 records)")?;
    ui.expect_count("view.output.line.", 1)?;
    ui.press("f5")?;
    ui.expect_count("view.output.line.", 2)?;
    ui.expect_text("view.output.line.1", "Reloaded auth.log (12 records)")?;

    // Tools > Summarize Levels is the menu route to the plugin command.
    choose(ui, "tools", "summarize-levels")?;
    ui.expect_output_contains("Summary of auth.log: 12 of 12 records shown")?;

    // Three ways to bring the Output panel forward.
    ui.click(BOTTOM_STATISTICS)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    choose(ui, "view", "output")?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click(BOTTOM_RECORD)?;
    ui.expect_selected(BOTTOM_OUTPUT, false)?;
    ui.press("ctrl-4")?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.click(BOTTOM_STATISTICS)?;
    ui.click(BOTTOM_OUTPUT)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.expect_selected(BOTTOM_STATISTICS, false)?;

    // Two ways to close the active document.
    ui.click(SOURCE_API)?;
    ui.expect_selected(TAB_API, true)?;
    ui.press("ctrl-w")?;
    ui.expect_absent(TAB_API)?;
    ui.expect_selected(TAB_AUTH, true)?;
    ui.expect_text("status.message", "Closed api.log")?;
    choose(ui, "file", "close-document")?;
    ui.expect_absent(TAB_AUTH)?;
    ui.expect_present("doc.empty")?;
    ui.checkpoint("end")
}

/// The edge between the left dock and the documents, as a point to press on.
fn left_divider(dock: &Rect) -> (f32, f32) {
    (dock.x + dock.width, dock.y + dock.height / 2.)
}

/// The edge between the documents and the bottom dock, as a point to press on.
fn bottom_divider(dock: &Rect) -> (f32, f32) {
    (dock.x + dock.width / 2., dock.y)
}

/// Brings the last tab of the dock `location` (`left` or `bottom`) into
/// view with the mouse wheel over its row of tabs, and selects it with the
/// pointer. Returns whether the tab lay partly or wholly outside the dock
/// before the wheel turned.
fn reach_last_tab(ui: &mut Ui<'_>, location: &str) -> Outcome<bool> {
    let prefix = format!("dock.{location}.tab.");
    let snapshot = ui.wait_for("the tabs of the dock", |snapshot| {
        !snapshot.with_prefix(&prefix).is_empty()
    })?;
    let last = snapshot
        .with_prefix(&prefix)
        .last()
        .map(|tab| tab.id.clone());
    let last = last.expect("the condition checked for tabs");
    reach_dock_tab(ui, location, &last)
}

fn reach_dock_tab(ui: &mut Ui<'_>, location: &str, tab: &str) -> Outcome<bool> {
    let dock = ui.visible(&format!("dock.{location}"))?.bounds;
    let drawn = ui.wait_for(&format!("`{tab}` to be drawn"), |snapshot| {
        snapshot.find(tab).is_some()
    })?;
    let mut node = drawn
        .find(tab)
        .expect("the condition found the tab")
        .clone();
    let fits = |node: &retrowork_workbench::semantics::UiNode| {
        node.visible
            .is_some_and(|seen| seen.width >= node.bounds.width - 0.5)
    };
    let clipped = !fits(&node);
    let strip = (dock.x + dock.width / 2., dock.y + 12.);
    let direction = if node.bounds.x < dock.x { -1 } else { 1 };
    while !fits(&node) {
        if node.bounds.width > dock.width {
            return Err(format!("`{tab}` is wider than the dock"));
        }
        let previous = node.bounds.x;
        ui.scroll_at(strip, direction * 3)?;
        let moved = ui.wait_for(&format!("`{tab}` to scroll into the dock"), |snapshot| {
            snapshot.find(tab).is_some_and(|node| {
                fits(node) || (node.bounds.x - previous) * (direction as f32) < -0.5
            })
        })?;
        node = moved
            .find(tab)
            .expect("the condition found the tab")
            .clone();
    }
    ui.click(tab)?;
    ui.expect_selected(tab, true)?;
    Ok(clipped)
}

/// Resizes both docks with the pointer, hides, shows and resets them with
/// View menu items and shortcuts, and reads every size from the snapshot.
pub fn dock_layout_controls(ui: &mut Ui<'_>) -> Outcome {
    let (width, height) = ui.window_size()?;
    let default = DockLayout::default();
    let (least_left, most_left) = DockLayout::limits(ViewLocation::Left, width);
    let dock_height = ui.visible("dock.area")?.bounds.height;
    let (least_bottom, most_bottom) = DockLayout::limits(ViewLocation::Bottom, dock_height);

    let left = ui.expect_extent("dock.left", false, default.left.size)?;
    let bottom = ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.checkpoint("docks-at-default-size")?;

    // Dragging a divider moves it with the pointer.
    let mark = ui.trace_mark()?;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + 120., y))?;
    let left = ui.expect_extent("dock.left", false, default.left.size + 120.)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.mouse_down", ""),
            ("ui.activate", "dock.left.divider"),
            ("layout.changed", "left"),
        ],
    )?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, y - 100.))?;
    let bottom = ui.expect_extent("dock.bottom", true, default.bottom.size + 100.)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "dock.bottom.divider"),
            ("layout.changed", "bottom"),
        ],
    )?;
    ui.checkpoint("docks-resized")?;

    // Far past either end, a dock stops at its limit.
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (width - 5., y))?;
    let left = ui.expect_extent("dock.left", false, most_left)?;
    // A wide left dock leaves the bottom tabs little room; the last one is
    // still reachable by scrolling their row.
    if !reach_last_tab(ui, "bottom")? {
        return Err("the bottom dock's last tab fits beside a left dock at its limit".into());
    }
    ui.checkpoint("last-bottom-tab-reached")?;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (2., y))?;
    ui.expect_extent("dock.left", false, least_left)?;
    reach_last_tab(ui, "left")?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, 1.))?;
    let bottom = ui.expect_extent("dock.bottom", true, most_bottom)?;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, height - 1.))?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;
    ui.checkpoint("docks-at-their-limits")?;

    // The View menu hides and shows each dock; the size comes back.
    let mark = ui.trace_mark()?;
    choose(ui, "view", "toggle-left-dock")?;
    ui.expect_absent("dock.left")?;
    ui.expect_absent("dock.left.tab.logs.sources")?;
    ui.expect_text("status.message", "Left Dock hidden")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.view.toggle-left-dock"),
            ("layout.changed", "left 140 hidden"),
        ],
    )?;
    ui.checkpoint("left-dock-hidden")?;
    choose(ui, "view", "toggle-left-dock")?;
    ui.expect_extent("dock.left", false, least_left)?;
    ui.expect_text("status.message", "Left Dock shown")?;
    choose(ui, "view", "toggle-bottom-dock")?;
    ui.expect_absent("dock.bottom")?;
    ui.expect_text("status.message", "Bottom Dock hidden")?;
    choose(ui, "view", "toggle-bottom-dock")?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;

    // The same with shortcuts.
    let mark = ui.trace_mark()?;
    ui.press("ctrl-b")?;
    ui.expect_absent("dock.left")?;
    ui.press("ctrl-j")?;
    ui.expect_absent("dock.bottom")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "ctrl-b"),
            ("ui.activate", "key.ctrl-b"),
            ("ui.key_down", "ctrl-j"),
            ("ui.activate", "key.ctrl-j"),
        ],
    )?;
    ui.checkpoint("both-docks-hidden")?;
    // Showing a view of a hidden dock shows the dock.
    ui.press("ctrl-4")?;
    ui.expect_extent("dock.bottom", true, least_bottom)?;
    ui.expect_selected(BOTTOM_OUTPUT, true)?;
    ui.press("ctrl-b")?;
    ui.expect_extent("dock.left", false, least_left)?;

    // Reset Layout restores the default sizes and shows both docks.
    choose(ui, "view", "reset-layout")?;
    ui.expect_extent("dock.left", false, default.left.size)?;
    ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.expect_text("status.message", "Layout reset")?;
    let left = ui.visible("dock.left")?.bounds;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + 60., y))?;
    ui.expect_extent("dock.left", false, default.left.size + 60.)?;
    ui.press("ctrl-j")?;
    ui.expect_absent("dock.bottom")?;
    ui.press("ctrl-0")?;
    ui.expect_extent("dock.left", false, default.left.size)?;
    ui.expect_extent("dock.bottom", true, default.bottom.size)?;
    ui.expect_trace(
        mark,
        &[("ui.key_down", "ctrl-0"), ("ui.activate", "key.ctrl-0")],
    )?;
    ui.checkpoint("layout-reset")
}

/// How far [`arrange_docks`] drags each divider.
const ARRANGED_LEFT_GAIN: f32 = 90.;
const ARRANGED_BOTTOM_GAIN: f32 = 60.;
const ARRANGED_LOWER_GAIN: f32 = 40.;
const ARRANGED_RIGHT_GAIN: f32 = 30.;

/// Leaves the docks the way [`expect_arranged_docks`] looks for after a
/// restart: every dock made larger with the pointer, Problems in the right dock,
/// Projects in front on the left, and then Outline and the left dock hidden.
pub fn arrange_docks(ui: &mut Ui<'_>) -> Outcome {
    let default = DockLayout::default();
    ui.click(PROJECTS_TAB)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    let left = ui.visible("dock.left")?.bounds;
    let (x, y) = left_divider(&left);
    ui.drag((x, y), (x + ARRANGED_LEFT_GAIN, y))?;
    ui.expect_extent("dock.left", false, default.left.size + ARRANGED_LEFT_GAIN)?;
    let bottom = ui.visible("dock.bottom")?.bounds;
    let (x, y) = bottom_divider(&bottom);
    ui.drag((x, y), (x, y - ARRANGED_BOTTOM_GAIN))?;
    ui.expect_extent(
        "dock.bottom",
        true,
        default.bottom.size + ARRANGED_BOTTOM_GAIN,
    )?;
    panes::choose_right_pane(ui, "projects.problems")?;
    let right = ui.visible("dock.right")?.bounds;
    let (x, y) = (right.x, right.y + right.height / 2.);
    ui.drag((x, y), (x - ARRANGED_RIGHT_GAIN, y))?;
    ui.expect_extent(
        "dock.right",
        false,
        default.right_width + ARRANGED_RIGHT_GAIN,
    )?;
    let lower = ui.visible("dock.left-lower")?.bounds;
    let (x, y) = bottom_divider(&lower);
    ui.drag((x, y), (x, y - ARRANGED_LOWER_GAIN))?;
    ui.expect_extent(
        "dock.left-lower",
        true,
        default.left_lower.size + ARRANGED_LOWER_GAIN,
    )?;
    toggle_outline_by_shortcut(ui, false)?;
    ui.press("ctrl-b")?;
    ui.expect_absent("dock.left")
}

/// Checks the layout [`arrange_docks`] left behind: the pane on the right, the
/// sizes, the hidden left panes and the view in front.
pub fn expect_arranged_docks(ui: &mut Ui<'_>) -> Outcome {
    let default = DockLayout::default();
    ui.expect_absent("dock.left")?;
    ui.expect_extent(
        "dock.bottom",
        true,
        default.bottom.size + ARRANGED_BOTTOM_GAIN,
    )?;
    ui.expect_extent(
        "dock.right",
        false,
        default.right_width + ARRANGED_RIGHT_GAIN,
    )?;
    let problems = panes::dock_tab(ViewLocation::Right, "projects.problems");
    ui.click(&problems)?;
    ui.expect_selected(&problems, true)?;
    ui.expect_absent(PROBLEMS_TAB)?;
    ui.press("ctrl-b")?;
    ui.expect_extent("dock.left", false, default.left.size + ARRANGED_LEFT_GAIN)?;
    ui.expect_selected(PROJECTS_TAB, true)?;
    ui.expect_absent("dock.left-lower")?;
    toggle_outline_by_shortcut(ui, true)?;
    ui.expect_extent(
        "dock.left-lower",
        true,
        default.left_lower.size + ARRANGED_LOWER_GAIN,
    )?;
    ui.expect_selected(PROJECTS_TAB, true)
}

fn process_plugin_action(ui: &mut Ui<'_>) -> Outcome {
    run_process_sample(ui)?;
    ui.checkpoint("plugin-output")
}

/// Opens a sample log and verifies the process package's visible result.
pub fn run_process_sample(ui: &mut Ui<'_>) -> Outcome {
    open_auth(ui)?;
    ui.press("ctrl-1")?;
    ui.expect_text("doc.summary", "3 of 12 records")?;

    let mark = ui.trace_mark()?;
    ui.click("menu.tools")?;
    ui.click("menu.tools.top-components")?;
    // The plugin sees what the user sees: the filtered records.
    ui.expect_output_contains("Top components in auth.log (3 records shown):")?;
    ui.expect_output_contains("2  auth.db")?;
    ui.expect_output_contains("1  auth.session")?;
    ui.expect_text("status.message", "Top components: 2 found")?;
    ui.expect_trace(
        mark,
        &[
            ("plugin.invoked", "sample.top-components"),
            ("plugin.completed", "sample.top-components"),
        ],
    )
}

/// Opens About from the Help menu and waits for the build details to render.
pub fn open_about_dialog(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("menu.help.about")?;
    ui.expect_present("dialog.retrowork.about.close")?;
    ui.expect_trace(mark, &[("dialog.opened", "retrowork.about")])
}

/// Exercises the installed workbench and the separately located sample packages.
fn installed_application(ui: &mut Ui<'_>) -> Outcome {
    const CLOSE: &str = "dialog.retrowork.about.close";
    ui.click("menu.help")?;
    open_about_dialog(ui)?;
    let version: String = serde_json::from_str(&ui.read_file("installed-version.json")?)
        .map_err(|error| format!("read installed CLI version: {error}"))?;
    for (index, line) in version.lines().enumerate() {
        let id = format!("view.retrowork.about.line.{index}");
        ui.expect_text(&id, line)?;
    }
    ui.checkpoint("about-build")?;
    ui.click(CLOSE)?;
    ui.expect_absent(CLOSE)?;
    ui.click("menu.help")?;
    open_about_dialog(ui)?;
    ui.press("escape")?;
    ui.expect_absent(CLOSE)?;
    process_plugin_action(ui)
}

/// Opens the sample counter by bringing its bottom dock tab into view.
pub fn open_native_sample(ui: &mut Ui<'_>) -> Outcome {
    reach_dock_tab(ui, "bottom", "dock.bottom.tab.sample.counter")?;
    ui.expect_text("view.sample.counter.value", "Count: 0")
}

/// Tests an independently rendered plugin control with pointer and keyboard input.
fn native_plugin_view(ui: &mut Ui<'_>) -> Outcome {
    open_native_sample(ui)?;
    ui.click("view.sample.counter.increment")?;
    ui.expect_text("view.sample.counter.value", "Count: 1")?;
    ui.expect_focused("view.sample.counter.increment")?;
    ui.press("enter")?;
    ui.expect_text("view.sample.counter.value", "Count: 2")?;
    ui.press("space")?;
    ui.expect_text("view.sample.counter.value", "Count: 3")?;
    ui.checkpoint("custom-control-updated")
}

/// Requests the real Open Folder picker and waits for the shortcut to arrive.
pub fn request_open_folder(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press("ctrl-o")?;
    ui.expect_trace(mark, &[("dialog.opened", "folder")])
}

/// Opens the two finder fixture projects. The ignored file that `alpha`'s
/// ignore rule hides is created first: the fixture's own ignore rule keeps
/// it out of version control, so it cannot ship with the fixture.
fn open_finder_projects(ui: &mut Ui<'_>) -> Outcome {
    ui.change_file(
        "fixtures/finder-alpha/ignored.rs",
        FileChange::Write("ignored source\n"),
    )?;
    for (directory, name) in [
        ("fixtures/finder-alpha", "alpha"),
        ("fixtures/finder-beta", "beta"),
    ] {
        let mark = ui.trace_mark()?;
        request_open_folder(ui)?;
        ui.choose_folder(Some(directory))?;
        ui.expect_trace(
            mark,
            &[("dialog.closed", "folder"), ("project.opened", name)],
        )?;
    }
    Ok(())
}

/// Types `text` into the Find File filter and waits for the finished list to
/// show exactly `count` files.
fn find_files(ui: &mut Ui<'_>, text: &str, count: usize) -> Outcome {
    ui.click("doc.filter")?;
    ui.press("ctrl-a")?;
    ui.type_text(text)?;
    ui.expect_text("doc.filter", text)?;
    ui.wait_for("a finished file search", |snapshot| {
        snapshot
            .text("doc.summary")
            .is_some_and(|summary| summary.contains("files |"))
    })?;
    ui.expect_count("doc.row.", count).map(drop)
}

/// Records a checkpoint after requiring that the Find File summary, when it
/// is shown, does not report lost change notifications: a quiet index is
/// not rereading in a loop.
fn finder_checkpoint(ui: &mut Ui<'_>, name: &str) -> Outcome {
    let snapshot = ui.wait_for("a drawn window", |_| true)?;
    if let Some(summary) = snapshot.text("doc.summary")
        && summary.contains("were lost")
    {
        return Err(format!(
            "the file list reports lost notifications: {summary}"
        ));
    }
    ui.checkpoint(name)
}

/// Requires that one request to open a file ran the command once and failed
/// nowhere, as a keystroke that also submits the filter would.
fn opened_once_by_command(ui: &mut Ui<'_>, mark: u64) -> Outcome {
    ui.expect_no_trace(mark, "command.failed")?;
    ui.expect_trace_count(mark, "command.executed", "finder.open", 1)
}

/// Runs a Tools menu item by pointer.
fn tools_item(ui: &mut Ui<'_>, item: &str) -> Outcome {
    ui.click("menu.tools")?;
    ui.click(&format!("menu.tools.{item}"))
}

/// Search Results coverage with native keyboard and pointer input.
pub const PROJECT_TEXT_SEARCH: &str = "project-text-search";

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

/// The Find File workflow for the projects `alpha` and `beta`, which are
/// already open and each hold `src/reader.rs`. `alpha` also has a generated
/// file and an `ignored.rs` that its `.gitignore` hides, which the caller must
/// have created before the project was opened. Every Find File control is operated.
pub fn search_and_open_files(ui: &mut Ui<'_>) -> Outcome {
    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "reader", 2)?;
    let snapshot = ui.expect_count("doc.row.", 2)?;
    let rows: Vec<&str> = snapshot
        .with_prefix("doc.row.")
        .iter()
        .filter_map(|row| snapshot.text(&row.id))
        .collect();
    if !(rows.iter().any(|row| row.contains("alpha"))
        && rows.iter().any(|row| row.contains("beta")))
    {
        return Err(format!("equal names must show their projects: {rows:?}"));
    }
    ui.click("doc.row.1")?;
    ui.expect_selected("doc.row.1", true)?;
    ui.press("alt-up")?;
    ui.expect_selected("doc.row.0", true)?;
    ui.press("alt-down")?;
    ui.expect_selected("doc.row.1", true)?;
    finder_checkpoint(ui, "duplicate-names-by-project")?;

    find_files(ui, "reader beta", 1)?;
    ui.expect_text_contains("doc.row.0", "beta")?;
    let mark = ui.trace_mark()?;
    ui.press("enter")?;
    ui.expect_text_contains("doc.source", "beta source")?;
    ui.expect_no_trace(mark, "command.failed")?;
    finder_checkpoint(ui, "opened-by-enter")?;

    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "ignored", 0)?;
    find_files(ui, "schema", 0)?;
    ui.expect_text_contains("doc.summary", "generated excluded")?;
    ui.press("ctrl-shift-g")?;
    ui.expect_count("doc.row.", 1)?;
    ui.expect_text_contains("doc.row.0", "Generated")?;
    ui.expect_text_contains("doc.summary", "generated included")?;
    finder_checkpoint(ui, "generated-included")?;
    tools_item(ui, "include-generated-sources")?;
    ui.expect_count("doc.row.", 0)?;
    ui.expect_text_contains("doc.summary", "generated excluded")?;

    find_files(ui, "reader", 2)?;
    ui.click("doc.row.1")?;
    tools_item(ui, "previous-result")?;
    ui.expect_selected("doc.row.0", true)?;
    tools_item(ui, "next-result")?;
    ui.expect_selected("doc.row.1", true)?;
    let mark = ui.trace_mark()?;
    tools_item(ui, "open-selected-file")?;
    ui.expect_text_contains("doc.source", "source")?;
    opened_once_by_command(ui, mark)?;
    finder_checkpoint(ui, "opened-by-menu")?;

    tools_item(ui, "find-file")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, "reader alpha", 1)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-enter")?;
    ui.expect_text_contains("doc.source", "alpha source")?;
    opened_once_by_command(ui, mark)?;
    ui.press("ctrl-p")?;
    find_files(ui, "reader beta", 1)?;
    let mark = ui.trace_mark()?;
    ui.press("ctrl-enter")?;
    ui.expect_text_contains("doc.source", "beta source")?;
    opened_once_by_command(ui, mark)?;
    let snapshot = ui.wait_for("one source tab per file", |_| true)?;
    let tabs = snapshot
        .with_prefix("doc.tab.projects.source:")
        .iter()
        .filter(|tab| !tab.id.ends_with(".close"))
        .count();
    if tabs != 2 {
        return Err(format!(
            "reopening a file must reuse its tab, found {tabs} tabs"
        ));
    }
    ui.press("ctrl-shift-r")?;
    ui.press("ctrl-p")?;
    ui.expect_count("doc.row.", 1)?;
    tools_item(ui, "refresh-file-list")?;
    ui.expect_count("doc.row.", 1)?;
    finder_checkpoint(ui, "shared-documents-and-refresh")
}

const BETA_READER: &str = "fixtures/finder-beta/src/reader.rs";

/// Opens `project`'s `reader.rs` with Find File.
fn find_reader(ui: &mut Ui<'_>, project: &str) -> Outcome {
    ui.press("ctrl-p")?;
    ui.expect_focused("doc.filter")?;
    find_files(ui, &format!("reader {project}"), 1)?;
    ui.press("ctrl-enter")?;
    expect_place(ui, project, 1, 1)
}

/// Waits until the editor shows `project`'s numbered text with the cursor at
/// `line` and `column`.
fn expect_place(ui: &mut Ui<'_>, project: &str, line: usize, column: usize) -> Outcome {
    let position = format!("Ln {line}, Col {column} ");
    let text = format!("{project} line {line}");
    ui.wait_for(
        &format!("`doc.position` {position}in {project}"),
        |snapshot| {
            (snapshot.text("doc.position")).is_some_and(|shown| shown.contains(&position))
                && snapshot.text("doc.source") == Some(text.as_str())
        },
    )
    .map(drop)
}

/// With both finder fixture projects open and their readers numbered, makes
/// the jumps [`walk_navigation_history`] walks back over.
pub fn jump_between_readers(ui: &mut Ui<'_>) -> Outcome {
    find_reader(ui, "alpha")?;
    go_to(ui, "40:3", "Ln 40, Col 3", "alpha line 40")?;
    find_reader(ui, "beta")
}

/// After [`jump_between_readers`], walks back to the start and forward
/// again by shortcut and by menu, ending at `alpha` line 40.
pub fn walk_navigation_history(ui: &mut Ui<'_>) -> Outcome {
    ui.press("alt-left")?;
    expect_place(ui, "alpha", 40, 3)?;
    ui.checkpoint("back-by-shortcut")?;
    ui.press("alt-left")?;
    expect_place(ui, "alpha", 1, 1)?;
    ui.press("alt-right")?;
    expect_place(ui, "alpha", 40, 3)?;
    let mark = ui.trace_mark()?;
    choose(ui, "go", "forward")?;
    expect_place(ui, "beta", 1, 1)?;
    ui.expect_trace_count(mark, "command.executed", "editor.forward", 1)?;
    ui.checkpoint("forward-by-menu")?;
    let mark = ui.trace_mark()?;
    choose(ui, "go", "back")?;
    expect_place(ui, "alpha", 40, 3)?;
    ui.expect_trace_count(mark, "command.executed", "editor.back", 1)
}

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
const PROJECT_MENU: &str = "context.tree.projects.tree";
/// Element id of the context menu of the editor.
const EDITOR_MENU: &str = "context.editor";

/// The item `item` of the open context menu `menu`.
fn context_item(menu: &str, item: &str) -> String {
    format!("{menu}.{item}")
}

/// Clicks item `item` of the open context menu `menu` and checks that the
/// menu closed and the click ran `command`.
fn choose_context(ui: &mut Ui<'_>, menu: &str, item: &str, command: &str) -> Outcome {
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
fn caret_point(ui: &mut Ui<'_>) -> Outcome<(f32, f32)> {
    let caret = ui.visible("doc.caret")?;
    let place = caret.visible.expect("`visible` returned it");
    Ok((place.x + 1., place.y + place.height / 2.))
}

/// Moves the cursor of the focused source to `line` and `column` with the
/// keyboard and returns where a right-click lands there.
fn caret_at(ui: &mut Ui<'_>, line: usize, column: usize) -> Outcome<(f32, f32)> {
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
fn ask_editor_context(ui: &mut Ui<'_>, point: (f32, f32), place: &str, item: &str) -> Outcome {
    ui.click("doc.source")?;
    ui.press("ctrl-end")?;
    right_click_text(ui, point, place)?;
    choose_context(ui, EDITOR_MENU, item, &format!("language-server.{item}"))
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
