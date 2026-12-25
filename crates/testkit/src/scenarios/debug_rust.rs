//! Exercises each debugging surface against the real Rust fixture.

use super::*;

pub(super) const SCENARIO: NativeScenario = NativeScenario {
    name: "debug-rust",
    proves: "starts a saved Cargo binary, inspects threads, stack and variables, edits watches and breakpoint rules, evaluates expressions, and controls execution through XTEST",
    run: NativeRun::DebugProject(debug_rust),
    checkpoints: &[
        "debug-threads",
        "debug-stack-end",
        "debug-enum",
        "debug-map",
        "debug-variables",
        "debug-watch-error",
        "debug-console",
        "debug-breakpoint-options",
        "debug-stack",
        "debug-watch-refreshed",
        "debug-value-set",
        "debug-session-ended",
    ],
};

const FIXTURE: &str = "fixtures/debug-rust";
const DEBUG_PATIENCE: Duration = Duration::from_secs(45);
const THREADS: &str = "view.rust.debug.stack.node.thread-";
const FRAMES: &str = "view.rust.debug.stack.node.frame-";
const VALUES: &str = "view.rust.debug.variables.node.";
const WATCHES: &str = "view.rust.debug.watches";
const CONSOLE: &str = "view.rust.debug.console";
const BREAKPOINT: &str = "view.rust.debug.breakpoint-options";

pub(super) fn debug_rust(ui: &mut Ui<'_>) -> Outcome {
    prepare_debug(ui)?;
    toggle_debug_breakpoint(ui)?;
    go_to_position(ui, "13", "Ln 13, Col 1")?;
    let mark = ui.trace_mark()?;
    ui.press("f9")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", "f9"),
            ("debug.breakpoint", "removed line 13"),
        ],
    )?;
    let source = ui.read_file(&format!("{FIXTURE}/src/main.rs"))?;
    let line = source
        .lines()
        .nth(8)
        .ok_or("debug fixture has no output line")?;
    let column = line
        .find("original")
        .ok_or("debug fixture has no launch marker")?
        + 1;
    go_to_position(ui, &format!("9:{column}"), &format!("Ln 9, Col {column}"))?;
    for _ in "original".chars() {
        ui.press("shift-right")?;
    }
    ui.type_text("saved in workbench")?;
    ui.expect_text(
        "doc.source",
        &line.replace("original", "saved in workbench"),
    )?;
    go_to_position(ui, "13", "Ln 13, Col 1")?;
    let mark = ui.trace_mark()?;
    ui.click("menu.debug")?;
    ui.click("menu.debug.breakpoint")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "menu.debug.breakpoint"),
            ("debug.breakpoint", "added line 13"),
        ],
    )?;
    ui.expect_text("doc.save-state", "Modified")?;

    for surface in ["menu", "toolbar", "keyboard"] {
        let started = ui.trace_mark()?;
        let launch_control = if surface == "toolbar" {
            ui.click(PROJECTS_TAB)?;
            ui.right_click(&project_node("target:debug-rust:bin:debug-rust"))?;
            choose_context(ui, PROJECT_MENU, "debug", "rust.debug")?;
            "context.tree.projects.tree.debug"
        } else {
            ui.click("menu.run")?;
            ui.click("menu.run.debug")?;
            "menu.run.debug"
        };
        ui.allowing(DEBUG_PATIENCE, |ui| {
            ui.expect_trace(
                started,
                &[
                    ("ui.activate", launch_control),
                    ("debug.location", "main.rs:13"),
                ],
            )
        })?;
        ui.expect_text_contains("doc.gutter.13", "Verified breakpoint")?;
        ui.expect_text_contains("doc.gutter.13", "Current execution line")?;
        if surface == "menu" {
            ui.expect_file(
                &format!("{FIXTURE}/run-here/debug-result"),
                "saved in workbench:two words:from configuration",
            )?;
            ui.checkpoint("verified-breakpoint")?;
            inspect_debug_stop(ui)?;
        } else if surface == "toolbar" {
            ui.expect_file(&format!("{FIXTURE}/debug-result"), "saved in workbench::")?;
        }

        for (item, key, event, result, detail) in [
            ("into", "alt-f11", "Into", "debug.location", "main.rs:3"),
            ("over", "f10", "Over", "debug.location", "main.rs:4"),
            ("out", "shift-f11", "Out", "debug.location", "main.rs:13"),
            ("continue", "f8", "Continue", "", ""),
            ("pause", "shift-f8", "Pause", "debug.stopped", ""),
            (
                "stop",
                "shift-f2",
                "Stop",
                "debug.ended",
                "Debugging stopped",
            ),
        ] {
            let mark = ui.trace_mark()?;
            let (input, value) = match surface {
                "menu" => {
                    ui.click("menu.debug")?;
                    let id = format!("menu.debug.{item}");
                    ui.click(&id)?;
                    ("ui.activate", id)
                }
                "toolbar" => {
                    let id = format!("toolbar.rust.debug.{item}");
                    ui.click(&id)?;
                    ("ui.activate", id)
                }
                _ => {
                    ui.press(key)?;
                    ("ui.key_down", key.into())
                }
            };
            ui.expect_trace(mark, &[(input, &value), ("debug.control", event)])?;
            if item == "continue" {
                ui.wait_for(
                    "Pause enabled, Continue disabled and execution marker cleared while running",
                    |snapshot| {
                        snapshot
                            .find("toolbar.rust.debug.pause")
                            .is_some_and(|node| node.disabled_reason.is_none())
                            && snapshot
                                .find("toolbar.rust.debug.continue")
                                .is_some_and(|node| node.disabled_reason.is_some())
                            && snapshot.find("doc.gutter.13").is_some()
                            && !snapshot.nodes.iter().any(|node| {
                                node.id.starts_with("doc.gutter.")
                                    && node.value.as_deref().is_some_and(|value| {
                                        value.contains("Current execution line")
                                    })
                            })
                    },
                )?;
                if surface == "menu" {
                    ui.checkpoint("continued")?;
                }
            } else {
                ui.expect_trace(mark, &[(result, detail)])?;
            }
            if surface == "menu" && item == "into" {
                switch_debug_frame(ui)?;
            }
            if surface == "menu" && item == "over" {
                ui.expect_text_contains("doc.gutter.4", "Current execution line")?;
                ui.expect_text_contains("doc.position", "Ln 4, Col 1")?;
                ui.checkpoint("stepped-over")?;
                inspect_arguments_and_watch(ui)?;
            }
        }
    }
    ui.expect_text("status.message", "Debugging stopped")?;
    // The controls and tabs of the session are gone with its profile. The
    // console stays, with what the program wrote, and the Debug menu opens the
    // others.
    ui.expect_absent("toolbar.rust.debug.stop")?;
    ui.expect_text("toolbar.profile", "Editing")?;
    ui.expect_absent(&panel_tab("variables"))?;
    select_panel_tab(ui, "console")?;
    debug_row(ui, CONSOLE, "debug fixture output")?;
    for panel in ["stack", "variables"] {
        open_debug_panel(ui, panel)?;
        select_panel_tab(ui, panel)?;
        ui.expect_text_contains(
            &format!("view.rust.debug.{panel}.empty"),
            "Nothing is being debugged",
        )?;
    }
    ui.click("menu.debug")?;
    ui.expect_absent("menu.debug.breakpoint-options")?;
    ui.press("escape")?;
    ui.checkpoint("debug-session-ended")
}

fn open_debug_panel(ui: &mut Ui<'_>, item: &str) -> Outcome {
    ui.click("menu.debug")?;
    ui.click(&format!("menu.debug.{item}"))
}

/// The tab of `panel` outside a session.
fn panel_tab(panel: &str) -> String {
    format!("dock.bottom.tab.rust.debug.{panel}")
}

fn select_panel_tab(ui: &mut Ui<'_>, panel: &str) -> Outcome {
    reach_dock_tab(ui, "bottom", &panel_tab(panel)).map(drop)
}

/// Brings `panel` to the front where the Debug profile has it.
fn select_session_tab(ui: &mut Ui<'_>, panel: &str) -> Outcome {
    let dock = match panel {
        "stack" => "left-lower",
        "console" => "bottom",
        _ => "right",
    };
    reach_dock_tab(ui, dock, &format!("dock.{dock}.tab.rust.debug.{panel}")).map(drop)
}

fn debug_row(ui: &mut Ui<'_>, prefix: &str, text: &str) -> Outcome<String> {
    let find = |snapshot: &UiSnapshot| {
        snapshot
            .nodes
            .iter()
            .find(|node| {
                node.id.starts_with(prefix)
                    && node.visible.is_some()
                    && (node.label.contains(text)
                        || node
                            .value
                            .as_deref()
                            .is_some_and(|value| value.contains(text)))
            })
            .map(|node| node.id.clone())
    };
    let snapshot = ui.wait_for_up_to(
        Duration::from_secs(15),
        &format!("debug row containing {text:?}"),
        |snapshot| find(snapshot).is_some(),
    )?;
    find(&snapshot).ok_or_else(|| format!("debug row disappeared: {text}"))
}

fn inspect_debug_stop(ui: &mut Ui<'_>) -> Outcome {
    open_debug_panel(ui, "stack")?;
    select_session_tab(ui, "stack")?;
    let main = debug_row(ui, THREADS, "debug-rust")?;
    ui.click(&main)?;
    ui.expect_selected(&main, true)?;
    // The stack of a thread opens below it.
    select_thread_with_key(ui, "end", "fixture-deep")?;
    ui.press("end")?;
    ui.expect_selected("view.rust.debug.stack.node.omitted", true)?;
    let mark = ui.trace_mark()?;
    ui.press("up")?;
    ui.expect_trace(
        mark,
        &[("ui.key_down", "up"), ("debug.location", "main.rs:")],
    )?;
    debug_row(ui, FRAMES, "park_worker")?;
    ui.checkpoint("debug-stack-end")?;

    select_thread_with_key(ui, "home", "debug-rust")?;
    select_thread_with_key(ui, "end", "fixture-deep")?;
    select_thread_with_key(ui, "up", "fixture-worker")?;
    debug_row(ui, FRAMES, "[No source]")?;
    ui.checkpoint("debug-threads")?;
    ui.click(&main)?;
    debug_row(ui, FRAMES, "main.rs:13")?;

    open_debug_panel(ui, "variables")?;
    select_session_tab(ui, "variables")?;
    let sample = debug_row(ui, VALUES, "sample =")?;
    ui.expect_text(&sample, "collapsed")?;
    let mark = ui.trace_mark()?;
    ui.click(&sample)?;
    ui.expect_trace(
        mark,
        &[("ui.mouse_down", ""), ("debug.variables.toggle", "")],
    )?;
    debug_row(ui, VALUES, "text = \"two words\"")?;
    let state = debug_row(ui, VALUES, "state = Ready(7)")?;
    ui.click(&state)?;
    debug_row(ui, &format!("{state}/"), "0 = 7")?;
    ui.checkpoint("debug-enum")?;
    ui.click(&state)?;
    let counts = debug_row(ui, VALUES, "counts = HashMap(size=1)")?;
    ui.click(&counts)?;
    debug_row(ui, &format!("{counts}/"), "[\"from configuration\"] = 3")?;
    ui.checkpoint("debug-map")?;
    ui.click(&counts)?;
    let items = debug_row(ui, VALUES, "items = Vec(size=3)")?;
    ui.click(&items)?;
    debug_row(ui, VALUES, "[0] = 11")?;
    ui.checkpoint("debug-variables")?;
    ui.click(&items)?;
    ui.expect_text(&items, "collapsed")?;
    ui.click(&sample)?;
    ui.expect_text(&sample, "collapsed")?;

    open_debug_panel(ui, "watches")?;
    select_session_tab(ui, "watches")?;
    submit(ui, WATCHES, "1 + 2")?;
    debug_row(ui, WATCHES, "1 + 2 = 3")?;
    // The field takes the expression of the row, to be typed over.
    ui.click(&format!("{WATCHES}.node.1"))?;
    ui.press("f2")?;
    ui.expect_text(&format!("{WATCHES}.input"), "1 + 2")?;
    ui.press("ctrl-a")?;
    ui.type_text("result")?;
    ui.press("enter")?;
    debug_row(ui, WATCHES, "result: No symbol")?;
    ui.checkpoint("debug-watch-error")?;

    open_debug_panel(ui, "console")?;
    select_session_tab(ui, "console")?;
    debug_row(ui, CONSOLE, "debug fixture output")?;
    submit(ui, CONSOLE, "1 + 2")?;
    debug_row(ui, &format!("{CONSOLE}.line."), "> 1 + 2")?;
    ui.wait_for("the console shows the expression result", |snapshot| {
        snapshot
            .nodes
            .iter()
            .any(|line| line.id.starts_with(&format!("{CONSOLE}.line.")) && line.label == "3")
    })?;
    ui.checkpoint("debug-console")?;

    open_debug_panel(ui, "breakpoint-options")?;
    ui.click(&format!("{BREAKPOINT}.node.condition"))?;
    submit(ui, BREAKPOINT, "1 == 1")?;
    debug_row(ui, BREAKPOINT, "Condition: 1 == 1")?;
    ui.click(&format!("{BREAKPOINT}.node.hit"))?;
    submit(ui, BREAKPOINT, "0")?;
    debug_row(ui, BREAKPOINT, "Hit count: 0")?;
    ui.checkpoint("debug-breakpoint-options")?;
    let close = "dialog.rust.debug.breakpoint-options.close";
    ui.click(close)?;
    // The closing dialog still occludes the menu until its exit finishes.
    ui.expect_absent(close)
}

fn submit(ui: &mut Ui<'_>, view: &str, text: &str) -> Outcome {
    ui.click(&format!("{view}.input"))?;
    ui.type_text(text)?;
    ui.press("enter")
}

fn switch_debug_frame(ui: &mut Ui<'_>) -> Outcome {
    select_session_tab(ui, "stack")?;
    let caller = debug_row(ui, FRAMES, "main.rs:13")?;
    let callee = debug_row(ui, FRAMES, "main.rs:3")?;
    ui.expect_selected(&callee, true)?;
    let thread = debug_row(ui, THREADS, "debug-rust")?;
    ui.click(&thread)?;
    ui.press("down")?;
    ui.expect_selected(&callee, true)?;
    let mark = ui.trace_mark()?;
    ui.press("down")?;
    ui.expect_trace(
        mark,
        &[("ui.key_down", "down"), ("debug.location", "main.rs:13")],
    )?;
    ui.expect_selected(&caller, true)?;
    select_caller(ui, &caller)?;
    ui.expect_text_contains("doc.position", "Ln 13, Col 1")?;
    ui.checkpoint("debug-stack")?;
    ui.click(&callee)?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 1")
}

/// Presses `key`, which brings the selection to the thread called `name`.
fn select_thread_with_key(ui: &mut Ui<'_>, key: &str, name: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.press(key)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.key_down", key),
            ("debug.thread", ""),
            ("debug.frame", ""),
        ],
    )?;
    let row = debug_row(ui, THREADS, name)?;
    ui.expect_selected(&row, true)
}

fn select_caller(ui: &mut Ui<'_>, row: &str) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(row)?;
    ui.expect_trace(
        mark,
        &[("ui.mouse_down", ""), ("debug.location", "main.rs:13")],
    )
}

fn inspect_arguments_and_watch(ui: &mut Ui<'_>) -> Outcome {
    select_session_tab(ui, "variables")?;
    debug_row(ui, VALUES, "input = 10")?;
    let result = debug_row(ui, VALUES, "result = 10")?;
    select_session_tab(ui, "watches")?;
    debug_row(ui, WATCHES, "result = 10")?;
    ui.checkpoint("debug-watch-refreshed")?;
    // A new value shows in both panes.
    select_session_tab(ui, "variables")?;
    ui.click(&result)?;
    ui.press("f2")?;
    ui.expect_text("dialog.set-value.name", "10")?;
    ui.press("ctrl-a")?;
    ui.type_text("12")?;
    ui.press("enter")?;
    debug_row(ui, VALUES, "result = 12")?;
    ui.checkpoint("debug-value-set")?;
    select_session_tab(ui, "watches")?;
    debug_row(ui, WATCHES, "result = 12")?;
    ui.click(&format!("{WATCHES}.node.1"))?;
    ui.press("delete")?;
    ui.expect_absent(&format!("{WATCHES}.node.1"))
}

/// Loads the Rust fixture.
pub fn prepare_debug(ui: &mut Ui<'_>) -> Outcome {
    ui.allowing(DEBUG_PATIENCE, |ui| {
        ui.double_click(&project_node("target:debug-rust:bin:debug-rust"))
    })?;
    ui.expect_text("doc.source", "#[inline(never)]")?;
    ui.click("menu.run")?;
    ui.expect_present("menu.run.debug")?;
    ui.expect_absent("menu.run.cargo.debug")?;
    ui.click("menu.run.run-configuration.Debug fixture")?;
    ui.expect_text(RUN_SELECTOR, "Debug fixture")
}

/// Sets the initial breakpoint and requires the pointer path in the trace.
pub fn toggle_debug_breakpoint(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click("doc.gutter.13")?;
    ui.expect_trace(
        mark,
        &[("ui.mouse_down", ""), ("debug.breakpoint", "added line 13")],
    )?;
    ui.expect_text_contains("doc.gutter.13", "· Breakpoint")
}
