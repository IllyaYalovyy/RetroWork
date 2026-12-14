//! Exercises each debugging surface against the real Rust fixture.

use super::*;

const FIXTURE: &str = "fixtures/debug-rust";
const DEBUG_PATIENCE: Duration = Duration::from_secs(45);
const STACK_ROWS: &str = "view.rust.debug.stack.row.";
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
        if surface == "menu" {
            ui.expect_present(SAVE_LAUNCH_CONFIRM)?;
            ui.expect_no_trace(started, "debug.starting")?;
            ui.click(SAVE_LAUNCH_CONFIRM)?;
        }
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
    ui.wait_for("the debugger toolbar is idle", |snapshot| {
        snapshot
            .find("toolbar.rust.debug.stop")
            .is_some_and(|node| node.disabled_reason.is_some())
    })?;
    for panel in ["stack", "variables", "watches", "console"] {
        select_panel_tab(ui, panel)?;
        ui.expect_text_contains(
            &format!("view.rust.debug.{panel}.empty"),
            "No active debug session",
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

fn select_panel_tab(ui: &mut Ui<'_>, panel: &str) -> Outcome {
    reach_dock_tab(ui, "bottom", &format!("dock.bottom.tab.rust.debug.{panel}")).map(drop)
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
    select_panel_tab(ui, "stack")?;
    let worker = debug_row(ui, STACK_ROWS, "fixture-worker")?;
    let main = debug_row(ui, STACK_ROWS, "Thread\tdebug-rust")?;
    let deep = debug_row(ui, STACK_ROWS, "fixture-deep")?;
    focus_stack_table(ui, &main)?;
    select_thread_with_key(ui, "up", &deep)?;
    ui.expect_text("view.rust.debug.stack.summary", "More frames omitted")?;
    let mark = ui.trace_mark()?;
    ui.press("end")?;
    ui.expect_trace(
        mark,
        &[("ui.key_down", "end"), ("debug.location", "main.rs:")],
    )?;
    let last = format!("{STACK_ROWS}{}", 3 + 256 - 1);
    ui.expect_selected(&last, true)?;
    ui.expect_text_contains(&last, "park_worker")?;
    ui.checkpoint("debug-stack-end")?;

    select_thread_with_key(ui, "home", &main)?;
    select_thread_with_key(ui, "down", &worker)?;
    debug_row(ui, STACK_ROWS, "No source")?;
    ui.checkpoint("debug-threads")?;
    select_thread_with_key(ui, "down", &deep)?;
    select_thread_with_key(ui, "up", &worker)?;
    ui.click(&main)?;
    debug_row(ui, STACK_ROWS, "main.rs:13")?;

    open_debug_panel(ui, "variables")?;
    select_panel_tab(ui, "variables")?;
    let sample = debug_row(ui, VALUES, "sample =")?;
    ui.expect_text(&sample, "collapsed")?;
    let mark = ui.trace_mark()?;
    ui.click(&sample)?;
    ui.expect_trace(
        mark,
        &[("ui.mouse_down", ""), ("debug.variables.toggle", "")],
    )?;
    debug_row(ui, VALUES, "text = \"two words\"")?;
    let state = debug_row(ui, VALUES, "state = debug_rust::State")?;
    ui.click(&state)?;
    debug_row(ui, VALUES, "Ready")?;
    ui.checkpoint("debug-enum")?;
    ui.click(&state)?;
    let counts = debug_row(ui, VALUES, "counts = HashMap(size=1)")?;
    ui.click(&counts)?;
    debug_row(ui, VALUES, "key0 = \"from configuration\"")?;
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
    select_panel_tab(ui, "watches")?;
    ui.click(&format!("{WATCHES}.node.new"))?;
    submit(ui, WATCHES, "1 + 2")?;
    debug_row(ui, WATCHES, "1 + 2 = 3")?;
    ui.click(&format!("{WATCHES}.node.1"))?;
    submit(ui, WATCHES, "result")?;
    debug_row(ui, WATCHES, "result = Error:")?;
    ui.checkpoint("debug-watch-error")?;

    open_debug_panel(ui, "console")?;
    select_panel_tab(ui, "console")?;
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
    select_panel_tab(ui, "stack")?;
    let caller = debug_row(ui, STACK_ROWS, "main.rs:13")?;
    let callee = debug_row(ui, STACK_ROWS, "main.rs:3")?;
    ui.expect_selected(&callee, true)?;
    let thread = debug_row(ui, STACK_ROWS, "Thread\tdebug-rust")?;
    focus_stack_table(ui, &thread)?;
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

fn focus_stack_table(ui: &mut Ui<'_>, first_row: &str) -> Outcome {
    let row = ui.visible(first_row)?.bounds;
    // Focus the header without changing the current selection.
    ui.click_at(row.x + 20., row.y - row.height / 2.)
}

fn select_thread_with_key(ui: &mut Ui<'_>, key: &str, row: &str) -> Outcome {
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
    ui.expect_selected(row, true)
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
    select_panel_tab(ui, "variables")?;
    debug_row(ui, VALUES, "input = 10")?;
    debug_row(ui, VALUES, "result = 10")?;
    select_panel_tab(ui, "watches")?;
    debug_row(ui, WATCHES, "result = 10")?;
    ui.checkpoint("debug-watch-refreshed")?;
    ui.click(&format!("{WATCHES}.node.1"))?;
    ui.click(&format!("{WATCHES}.node.remove"))?;
    ui.expect_absent(&format!("{WATCHES}.node.1"))
}

/// Stops inside the fixture's work function so a fault can target its caller row.
pub fn prepare_debug_frame(ui: &mut Ui<'_>) -> Outcome {
    prepare_debug(ui)?;
    toggle_debug_breakpoint(ui)?;
    ui.click("menu.run")?;
    ui.click("menu.run.debug")?;
    ui.allowing(DEBUG_PATIENCE, |ui| {
        ui.expect_trace(0, &[("debug.location", "main.rs:13")])
    })?;
    let mark = ui.trace_mark()?;
    ui.press("alt-f11")?;
    ui.expect_trace(mark, &[("debug.location", "main.rs:3")])?;
    open_debug_panel(ui, "stack")
}

/// Exercises the same source navigation used in the normal debug scenario.
pub fn click_debug_caller(ui: &mut Ui<'_>) -> Outcome {
    let caller = debug_row(ui, STACK_ROWS, "main.rs:13")?;
    select_caller(ui, &caller)
}

/// Loads the Rust fixture before testing pointer delivery.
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
    ui.expect_text_contains("doc.gutter.13", "Unverified breakpoint")
}

const TEST_PROJECT: &str = "fixtures/debug-tests";
const PROCESS_FILTER: &str = "view.rust.debug.processes.filter";
const PROCESS_CLOSE: &str = "dialog.rust.debug.processes.close";
const PROCESS_ROWS: &str = "view.rust.debug.processes.row.";

pub(super) fn debug_test_and_attach(ui: &mut Ui<'_>) -> Outcome {
    ui.allowing(DEBUG_PATIENCE, |ui| {
        ui.double_click(&project_node("target:debug-tests:lib:debug_tests"))
    })?;
    let mark = ui.trace_mark()?;
    ui.click("menu.run")?;
    ui.click("menu.run.test")?;
    ui.allowing(DEBUG_PATIENCE, |ui| {
        ui.expect_trace(mark, &[("task.finished", "succeeded")])
    })?;
    let selected = format!("{TEST_PROJECT}/selected-ran");
    let sibling = format!("{TEST_PROJECT}/sibling-ran");
    ui.expect_file(&selected, "selected")?;
    ui.expect_file(&sibling, "sibling")?;
    ui.change_file(&sibling, FileChange::Remove)?;

    go_to_position(ui, "5", "Ln 5, Col 1")?;
    ui.press("end")?;
    ui.type_text(" // save this before debugging")?;
    ui.press("f9")?;
    ui.expect_text_contains("doc.gutter.5", "Unverified breakpoint")?;
    let mark = ui.trace_mark()?;
    select_debug_result(ui)?;
    ui.click("menu.run")?;
    ui.click("menu.run.debug-test")?;
    ui.click("dialog.save-before-launch.cancel")?;
    ui.expect_trace(mark, &[("dialog.closed", "save-before-launch.cancel")])?;
    ui.expect_no_trace(mark, "debug.starting")?;
    ui.expect_no_trace(mark, "task.started")?;
    ui.expect_text("doc.save-state", "Modified")?;
    ui.checkpoint("debug-test-cancelled")?;

    for surface in ["run-menu", "result", "cursor"] {
        ui.change_file(&selected, FileChange::Remove)?;
        let mark = ui.trace_mark()?;
        match surface {
            "result" => {
                let row = select_debug_result(ui)?;
                ui.right_click(&row)?;
                choose_context(ui, TEST_MENU, "debug-test", "rust.debug-test")?;
            }
            "cursor" => {
                go_to_position(ui, "5", "Ln 5, Col 1")?;
                let item = "menu.run.debug-test-at-cursor";
                ui.click("menu.run")?;
                wait_for_cursor_menu(ui, item, None)?;
                ui.click(item)?;
            }
            _ => {
                ui.click("menu.run")?;
                ui.click("menu.run.debug-test")?;
                ui.click(SAVE_LAUNCH_CONFIRM)?;
            }
        }
        ui.allowing(DEBUG_PATIENCE, |ui| {
            ui.expect_trace(
                mark,
                &[
                    ("task.started", "--no-run"),
                    ("debug.starting", ""),
                    ("debug.location", "src/lib.rs:5"),
                ],
            )
        })?;
        ui.expect_text_contains("doc.gutter.5", "Current execution line")?;
        ui.checkpoint(&format!("debug-test-{surface}"))?;
        ui.press("f8")?;
        ui.allowing(DEBUG_PATIENCE, |ui| {
            ui.expect_trace(mark, &[("debug.ended", "")])
        })?;
        ui.expect_file(&selected, "selected")?;
        if ui.read_file(&sibling).is_ok() {
            return Err(format!("the sibling test ran during {surface}"));
        }
        ui.expect_trace_count(mark, "debug.starting", "", 1)?;
    }

    prepare_attach_process(ui)?;
    ui.click(PROCESS_CLOSE)?;
    ui.expect_absent(PROCESS_FILTER)?;
    prepare_attach_process(ui)?;
    ui.press("escape")?;
    ui.expect_absent(PROCESS_FILTER)?;
    prepare_attach_process(ui)?;
    ui.checkpoint("filtered-process")?;
    let denied = ui.trace_mark()?;
    attach_selected_process(ui)?;
    ui.allowing(DEBUG_PATIENCE, |ui| {
        ui.expect_trace(denied, &[("debug.failed", "ptrace")])
    })?;
    ui.expect_text_contains("status.message", "ask your administrator")?;
    ui.checkpoint("attach-denied")?;

    ui.change_file("allow-test-attach", FileChange::Write("enable"))?;
    ui.expect_file("attach-enabled", "enable")?;
    for shortcut in [false, true] {
        prepare_attach_process(ui)?;
        let mark = ui.trace_mark()?;
        attach_selected_process(ui)?;
        ui.allowing(DEBUG_PATIENCE, |ui| {
            ui.expect_trace(mark, &[("debug.stopped", "")])
        })?;
        ui.expect_text_contains("status.message", "Debugger stopped")?;
        if !shortcut {
            ui.checkpoint("attached")?;
        }
        let stopped_tick = ui.read_file("attach-heartbeat")?;
        if shortcut {
            ui.press("shift-f2")?;
        } else {
            ui.click("menu.debug")?;
            ui.click("menu.debug.detach")?;
        }
        ui.allowing(DEBUG_PATIENCE, |ui| {
            ui.expect_trace(mark, &[("debug.ended", "Debugger detached")])
        })?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while ui.read_file("attach-heartbeat")? == stopped_tick {
            if std::time::Instant::now() >= deadline {
                return Err("fixture heartbeat did not resume after detach".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        ui.expect_text("status.message", "Debugger detached")?;
    }
    ui.checkpoint("detached")
}

fn select_debug_result(ui: &mut Ui<'_>) -> Outcome<String> {
    ui.click(TEST_RESULTS_TAB)?;
    let row = test_item(ui, "passed  tests::selected")?;
    ui.click(&row)?;
    ui.expect_selected(&row, true)?;
    Ok(row)
}

/// Filters the process dialog and selects the known live process.
pub fn prepare_attach_process(ui: &mut Ui<'_>) -> Outcome {
    let pid = ui.read_file("attach-pid")?;
    ui.click("menu.run")?;
    ui.click("menu.run.attach-to-process")?;
    ui.click(PROCESS_FILTER)?;
    ui.type_text("retrowork-dap")?;
    debug_row(ui, PROCESS_ROWS, &format!("retrowork-dap\t{pid}"))?;
    ui.press("ctrl-a")?;
    ui.type_text(&pid)?;
    ui.expect_text(PROCESS_FILTER, &pid)?;
    let row_by_pid = debug_row(ui, PROCESS_ROWS, &format!("retrowork-dap\t{pid}"))?;
    ui.click(&row_by_pid)?;
    ui.expect_selected(&row_by_pid, true)?;
    ui.click(PROCESS_FILTER)
}

/// Submits the process picker using the focused filter's Enter key.
pub fn attach_selected_process(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    let pid = ui.read_file("attach-pid")?;
    ui.press("enter")?;
    ui.expect_trace(mark, &[("ui.key_down", "enter"), ("debug.attach", &pid)])
}
