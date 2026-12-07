//! Native input for Cargo's project actions.

use super::*;

/// Exercises Cargo project actions, their diagnostics and documentation.
pub const CARGO_ACTIONS: &str = "cargo-project-actions";
/// Drops the click that starts Check from the Run menu.
pub const DROPPED_CARGO_CHECK: &str = "dropped-cargo-check-menu-item";

const PROJECT: &str = "cargo-actions";
const SOURCE: &str = "cargo-actions/tool/src/main.rs";
const INDEX: &str = "cargo-actions/cargo artifacts/doc/tool/index.html";
const INDEX_URL: &str = "/cargo-actions/cargo%20artifacts/doc/tool/index.html";
const CHECK_ITEM: &str = "menu.run.cargo.check";
const OPEN_DOCS: &str = "menu.run.open-generated-documentation";
const CHECK_KEY: &str = "ctrl-shift-f8";
const FIXED: &str = "fn main() {\n    let values: Vec<_> = std::env::args().collect();\n    if values.len() == 0 { println!(\"empty\"); }\n}\n";

/// Opens the Run menu with the workspace selected.
pub fn prepare_cargo_check(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_present(&project_node("unit:tool"))?;
    ui.click("menu.run")?;
    ui.expect_present(CHECK_ITEM)
}

/// Starts Check through the visible menu item.
pub fn choose_cargo_check(ui: &mut Ui<'_>) -> Outcome {
    let mark = ui.trace_mark()?;
    ui.click(CHECK_ITEM)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", CHECK_ITEM), ("task.started", "cargo check")],
    )
}

fn problem(ui: &mut Ui<'_>, message: &str, line: usize) -> Outcome {
    ui.click(PROBLEMS_TAB)?;
    let location = format!("tool/src/main.rs:{line}:");
    let find = |snapshot: &UiSnapshot| {
        snapshot
            .with_prefix("view.projects.problems.row.")
            .into_iter()
            .find_map(|row| {
                let cells = row.value.as_deref()?;
                (cells.contains(message) && cells.contains(&location) && cells.ends_with("\tCargo"))
                    .then(|| row.id.clone())
            })
    };
    let snapshot = ui.wait_for(message, |snapshot| find(snapshot).is_some())?;
    ui.click(&find(&snapshot).expect("the Cargo problem was found"))?;
    let (_, title) = selected_document(ui, "projects.source")?;
    if title != "main.rs" {
        return Err(format!("Cargo problem opened {title:?} instead of main.rs"));
    }
    ui.expect_text_contains("doc.position", &format!("Ln {line},"))
}

fn finished(ui: &mut Ui<'_>, mark: u64, command: &str, result: &str) -> Outcome {
    ui.expect_trace(mark, &[("task.started", command)])?;
    ui.allowing(Duration::from_secs(45), |ui| {
        ui.expect_trace(
            mark,
            &[("task.started", command), ("task.finished", result)],
        )
    })?;
    ui.expect_selected(BUILD_OUTPUT_TAB, true)?;
    expect_task(ui, result)?;
    expect_stopped_output(ui, &[command])
}

fn run_item(ui: &mut Ui<'_>, action: &str, command: &str, result: &str) -> Outcome {
    ui.click("menu.run")?;
    let mark = ui.trace_mark()?;
    ui.click(&format!("menu.run.cargo.{action}"))?;
    finished(ui, mark, command, result)
}

fn select(ui: &mut Ui<'_>, node: &str) -> Outcome {
    let id = project_node(node);
    reveal_project_item(ui, &id)?;
    ui.click(&id)?;
    ui.expect_selected(&id, true)
}

pub(super) fn run(ui: &mut Ui<'_>) -> Outcome {
    ui.allowing(Duration::from_secs(45), exercise)
}

fn exercise(ui: &mut Ui<'_>) -> Outcome {
    prepare_cargo_check(ui)?;
    ui.checkpoint("cargo-run-menu")?;
    let mark = ui.trace_mark()?;
    choose_cargo_check(ui)?;
    finished(ui, mark, "cargo check", "Check cargo-actions: failed")?;
    problem(ui, "mismatched types", 2)?;
    ui.checkpoint("check-problem")?;

    ui.click("doc.source")?;
    for key in ["ctrl-home", "down", "shift-down", "backspace"] {
        ui.press(key)?;
    }
    ui.press("ctrl-s")?;
    ui.expect_text("doc.save-state", "Saved")?;
    ui.expect_file(SOURCE, FIXED)?;
    select(ui, "target:tool:bin:tool")?;
    run_item(
        ui,
        "clippy",
        "cargo-clippy clippy -p tool --bin tool",
        "Clippy bin tool: succeeded",
    )?;
    problem(ui, "[clippy::len_zero]", 3)?;
    ui.checkpoint("clippy-problem")?;

    run_item(
        ui,
        "doc",
        "cargo doc -p tool --bin tool",
        "Build Documentation bin tool: succeeded",
    )?;
    expect_stopped_output(ui, &["Open the index from Run"])?;
    expect_stopped_output(ui, &["cargo doc -p tool --bin tool"])?;
    inspect_command_tooltip(
        ui,
        "cargo doc -p tool --bin tool",
        "--no-deps",
        "documentation-command",
    )?;
    if !ui.read_file(INDEX)?.contains("tool") {
        return Err("Cargo did not produce the tool documentation index".into());
    }
    ui.click("menu.run")?;
    ui.visible(OPEN_DOCS)?;
    ui.checkpoint("open-generated-documentation")?;
    let mark = ui.trace_mark()?;
    ui.click(OPEN_DOCS)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", OPEN_DOCS), ("desktop.open-url", INDEX_URL)],
    )?;
    ui.expect_file("opened-documentation", "tool index\n")?;

    let root = project_node("project");
    ui.right_click(&root)?;
    ui.press("escape")?;
    ui.expect_selected(&root, true)?;
    run_item(
        ui,
        "clean",
        "cargo clean --color",
        "Clean cargo-actions: succeeded",
    )?;
    if ui.read_file(INDEX).is_ok() {
        return Err("workspace Clean left the generated index".into());
    }
    expect_disabled_after_clean(ui)?;

    for (action, command, result) in [
        ("check", "cargo check -p tool", "Check tool: succeeded"),
        (
            "clippy",
            "cargo-clippy clippy -p tool",
            "Clippy tool: succeeded",
        ),
        (
            "doc",
            "cargo doc -p tool",
            "Build Documentation tool: succeeded",
        ),
        ("clean", "cargo clean -p tool", "Clean tool: succeeded"),
    ] {
        let node = project_node("unit:tool");
        reveal_project_item(ui, &node)?;
        ui.right_click(&node)?;
        if action == "check" {
            ui.visible(&context_item(PROJECT_MENU, "cargo.check"))?;
            ui.expect_absent(&context_item(PROJECT_MENU, "ninja.clean"))?;
            ui.checkpoint("cargo-project-context")?;
        }
        let mark = ui.trace_mark()?;
        choose_context(
            ui,
            PROJECT_MENU,
            &format!("cargo.{action}"),
            &format!("projects.action.cargo.{action}"),
        )?;
        finished(ui, mark, command, result)?;
    }

    select(ui, "target:tool:bin:tool")?;
    for (key, command, result) in [
        (
            "ctrl-shift-f9",
            "cargo-clippy clippy -p tool --bin tool",
            "Clippy bin tool: succeeded",
        ),
        (
            "ctrl-shift-f12",
            "cargo doc -p tool --bin tool",
            "Build Documentation bin tool: succeeded",
        ),
        (
            "ctrl-shift-f11",
            "cargo clean -p tool",
            "Clean bin tool: succeeded",
        ),
    ] {
        let mark = ui.trace_mark()?;
        ui.press(key)?;
        ui.expect_trace(mark, &[("ui.activate", &format!("key.{key}"))])?;
        finished(ui, mark, command, result)?;
    }

    // Keep a real Cargo check running while exercising disabled actions and Stop.
    ui.change_file(&format!("{PROJECT}/tool/hold"), FileChange::Write("hold"))?;
    let mark = ui.trace_mark()?;
    ui.press(CHECK_KEY)?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-shift-f8"),
            ("task.started", "cargo check -p tool --bin tool"),
        ],
    )?;
    ui.expect_file("cargo-actions/tool/hold-ready", "waiting")?;
    ui.click("menu.run")?;
    for action in ["cargo.check", "cargo.clippy", "cargo.clean", "cargo.doc"] {
        expect_disabled(ui, "menu.run", action, "a task is already running")?;
    }
    ui.click("menu.run.stop")?;
    ui.expect_trace(
        mark,
        &[("task.cancel", "Check"), ("task.finished", "cancelled")],
    )?;
    ui.expect_trace_count(mark, "task.started", "Check", 1)?;
    expect_task(ui, "Check bin tool: cancelled")?;
    ui.checkpoint("check-stopped")?;

    ui.change_file(&format!("{PROJECT}/tool/hold"), FileChange::Remove)?;
    let mark = ui.trace_mark()?;
    ui.press(CHECK_KEY)?;
    finished(
        ui,
        mark,
        "cargo check -p tool --bin tool",
        "Check bin tool: succeeded",
    )?;
    ui.checkpoint("check-retried")
}

fn expect_disabled_after_clean(ui: &mut Ui<'_>) -> Outcome {
    ui.click("menu.run")?;
    expect_disabled(
        ui,
        "menu.run",
        "open-generated-documentation",
        "build documentation",
    )?;
    ui.press("escape")
}
