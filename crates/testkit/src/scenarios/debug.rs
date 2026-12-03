//! Exercises each debugging surface against the real Rust fixture.

use super::*;

const FIXTURE: &str = "fixtures/debug-rust";
const DEBUG_PATIENCE: Duration = Duration::from_secs(45);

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
        ui.click("menu.run")?;
        ui.click("menu.run.debug")?;
        if surface == "menu" {
            ui.expect_present(SAVE_LAUNCH_CONFIRM)?;
            ui.expect_no_trace(started, "debug.starting")?;
            ui.click(SAVE_LAUNCH_CONFIRM)?;
        }
        ui.allowing(DEBUG_PATIENCE, |ui| {
            ui.expect_trace(
                started,
                &[
                    ("ui.activate", "menu.run.debug"),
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
            if surface == "menu" && item == "over" {
                ui.expect_text_contains("doc.gutter.4", "Current execution line")?;
                ui.expect_text_contains("doc.position", "Ln 4, Col 1")?;
                ui.checkpoint("stepped-over")?;
            }
        }
    }
    ui.expect_text("status.message", "Debugging stopped")?;
    ui.wait_for("the debugger toolbar is idle", |snapshot| {
        snapshot
            .find("toolbar.rust.debug.stop")
            .is_some_and(|node| node.disabled_reason.is_some())
    })?;
    ui.checkpoint("debug-session-ended")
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
