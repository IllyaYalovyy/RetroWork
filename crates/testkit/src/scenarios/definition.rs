//! Definition navigation through the default editor and real rust-analyzer.

use super::*;

/// The native editor definition workflow.
pub const RUST_DEFINITION: &str = "rust-editor-definition";
/// Leaves the click in place while withholding Control.
pub const DROPPED_DEFINITION_CONTROL: &str = "dropped-control-following-definition";

const METHOD_DEFINITION: &str = "Ln 4, Col 12";
const POINTER_ORIGIN: &str = "Ln 3, Col 18";
const LINK: &str = "doc.definition-link";
const DEFINITION: &str = "language-server.definition";

/// Gives this scenario its own callers and definitions in the copied workspace.
pub fn seed_definitions(workspace: &Path) -> std::io::Result<()> {
    std::fs::write(
        workspace.join("app/src/main.rs"),
        "fn main() {\n    let label = \"🚀\";\n    let label = label.len();\n    let _ = label;\n    let _ = (\"🚀\", greeter::Speaker.message());\n    missing_definition();\n}\n",
    )?;
    let library = workspace.join("greeter/src/lib.rs");
    let original = std::fs::read_to_string(&library)?;
    std::fs::write(
        library,
        format!(
            "pub struct Speaker;\n\nimpl Speaker {{\n    pub fn message(&self) -> &'static str {{\n        \"hello\"\n    }}\n}}\n\n{original}"
        ),
    )
}

pub(super) fn run(ui: &mut Ui<'_>) -> Outcome {
    select_workspace_main(ui)?;
    wait_for_rust_symbol_navigation(ui)?;
    exercise(ui)
}

/// Exercises selection, F12 and the modified pointer through their normal input paths.
pub fn exercise(ui: &mut Ui<'_>) -> Outcome {
    ui.expect_text("doc.definition-gesture", "Ctrl+Click for definition")?;
    let footer_height = ui.visible("doc.position")?.bounds.height;
    let line_height = ui.visible("status.modules")?.bounds.height;
    if (footer_height - line_height).abs() > 1. {
        return Err(format!(
            "the source status with the definition hint is {footer_height}px tall, expected one {line_height}px row"
        ));
    }
    let (main, _) = selected_document(ui, "projects.source")?;

    // Ordinary mouse selection still selects source text.
    let start = caret_at(ui, 4, 13)?;
    let (end_x, end_y) = caret_at(ui, 4, 18)?;
    let end = (end_x - 2., end_y);
    ui.drag(start, end)?;
    ui.expect_text("doc.selection", "label")?;
    ui.checkpoint("plain-selection")?;

    // The mouse stays on line 4. F12 runs at the caret on its shadowed use.
    caret_at(ui, 4, 15)?;
    let mark = ui.trace_mark()?;
    until_answered(
        ui,
        |ui| ui.press("f12"),
        |snapshot| at(snapshot, "Ln 3, Col 9"),
    )?;
    ui.expect_trace(
        mark,
        &[("ui.activate", "key.f12"), ("command.executed", DEFINITION)],
    )?;
    ui.expect_selected(&main, true)?;
    ui.expect_focused("doc.source")?;
    ui.expect_selected(NAVIGATION_TAB, false)?;
    ui.checkpoint("shadowed-binding")?;
    ui.press("alt-left")?;
    ui.expect_text_contains("doc.position", "Ln 4, Col 15")?;
    ui.press("alt-right")?;
    ui.expect_text_contains("doc.position", "Ln 3, Col 9")?;

    let pointer = prepare_definition_pointer(ui)?;
    let mark = ui.trace_mark()?;
    ui.with_control(pointer, |ui| {
        let link = ui.visible(LINK)?.bounds;
        if pointer.0 < link.x
            || pointer.0 > link.x + link.width
            || pointer.1 < link.y
            || pointer.1 > link.y + link.height
        {
            return Err(format!(
                "the definition underline misses the pointer at {pointer:?}"
            ));
        }
        ui.expect_text_contains("doc.position", POINTER_ORIGIN)?;
        ui.checkpoint("definition-affordance")
    })?;
    ui.expect_absent(LINK)?;
    ui.expect_trace_count(mark, "command.executed", DEFINITION, 0)?;

    follow_method_definition(ui, pointer)?;
    ui.expect_focused("doc.source")?;
    ui.expect_selected(NAVIGATION_TAB, false)?;
    ui.checkpoint("method-definition")?;
    ui.press("alt-left")?;
    ui.expect_selected(&main, true)?;
    ui.expect_text_contains("doc.position", POINTER_ORIGIN)?;
    ui.expect_focused("doc.source")?;
    ui.checkpoint("definition-back")?;
    ui.press("alt-right")?;
    ui.wait_for("the method definition again", at_method)?;
    ui.expect_focused("doc.source")?;
    ui.checkpoint("definition-forward")?;

    ui.press("alt-left")?;
    caret_at(ui, 6, 8)?;
    until_answered(
        ui,
        |ui| ui.press("f12"),
        |snapshot| {
            snapshot.text("status.message") == Some("No definitions of `missing_definition` found")
        },
    )?;
    ui.expect_selected(&main, true)?;
    ui.expect_selected(NAVIGATION_TAB, false)?;
    ui.expect_focused("doc.source")?;
    ui.checkpoint("definition-unavailable")?;

    ui.change_file(
        "config/keymap.toml",
        FileChange::Write(
            "workbench.\"language-server.definition\" = \"ctrl-f12\"\neditor.\"language-server.definition\" = \"ctrl-f12\"\n",
        ),
    )?;
    ui.click("menu.go")?;
    ui.expect_text("menu.go.definition", "Ctrl+F12")?;
    ui.press("escape")?;
    caret_at(ui, 4, 15)?;
    let mark = ui.trace_mark()?;
    ui.press("f12")?;
    ui.expect_trace_count(mark, "command.executed", DEFINITION, 0)?;
    until_answered(
        ui,
        |ui| ui.press("ctrl-f12"),
        |snapshot| at(snapshot, "Ln 3, Col 9"),
    )?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.ctrl-f12"),
            ("command.executed", DEFINITION),
        ],
    )?;
    ui.checkpoint("definition-rebound")
}

/// Measures the method's drawn position, checks the plain click and puts the caret on another symbol.
pub fn prepare_definition_pointer(ui: &mut Ui<'_>) -> Outcome<(f32, f32)> {
    let pointer = caret_at(ui, 5, 38)?;
    caret_at(ui, 3, 18)?;
    let mark = ui.trace_mark()?;
    ui.click_at(pointer.0, pointer.1)?;
    ui.expect_text_contains("doc.position", "Ln 5, Col 38")?;
    ui.expect_trace_count(mark, "command.executed", DEFINITION, 0)?;
    caret_at(ui, 3, 18)?;
    Ok(pointer)
}

/// Follows the method under the pointer before checking its exact workspace destination.
pub fn follow_method_definition(ui: &mut Ui<'_>, pointer: (f32, f32)) -> Outcome {
    until_answered(
        ui,
        |ui| {
            let mark = ui.trace_mark()?;
            ui.with_control(pointer, |ui| ui.click_at(pointer.0, pointer.1))?;
            ui.expect_trace(
                mark,
                &[
                    ("ui.mouse_down", ""),
                    ("ui.activate", "doc.definition-click"),
                    ("command.executed", DEFINITION),
                ],
            )
        },
        at_method,
    )
}

fn at(snapshot: &UiSnapshot, position: &str) -> bool {
    snapshot
        .text("doc.position")
        .is_some_and(|text| text.contains(position))
}

fn at_method(snapshot: &UiSnapshot) -> bool {
    at(snapshot, METHOD_DEFINITION)
        && snapshot
            .with_prefix("doc.tab.projects.source:")
            .iter()
            .any(|tab| tab.selected && tab.id.ends_with("/greeter/src/lib.rs"))
        && snapshot
            .text("doc.source")
            .is_some_and(|line| line.contains("fn message"))
}
