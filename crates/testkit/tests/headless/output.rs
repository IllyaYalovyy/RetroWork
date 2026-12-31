//! The lines that a program printed: selecting, copying and searching them, and
//! going to the places in files that they name.

use super::*;
use retrowork_platform::{FocusTarget, TextLine, TextLog, TextModel};
use std::cell::RefCell;

const PRINT: &str = "ctrl-alt-shift-y";
const LINES: &str = "view.test.printer.lines";
const ERROR: &str = "error at note.txt:2:5, see https://example.invalid/e1.";

/// A view of lines that a command prints.
struct Printer {
    lines: Rc<RefCell<TextLog>>,
    folder: PathBuf,
}

impl ViewProvider for Printer {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel {
            lines: self.lines.borrow().clone(),
            folder: Some(self.folder.clone()),
            ..TextModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::OpenPlace(path, point) = event {
            retrowork_editor::open_source(cx.shell, &path, point);
            cx.shell.request_focus(FocusTarget::DocumentEditor);
        }
        Ok(())
    }
}

struct PrinterModule(PathBuf);

impl Module for PrinterModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.printer", "Printer", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let (view, lines) = (ViewId::literal("test.printer"), Rc::default());
        let printer = Printer {
            lines: Rc::clone(&lines),
            folder: self.0.clone(),
        };
        let bottom = ViewLocation::Bottom;
        cx.view(view.clone(), "Printed", bottom, 0, Rc::new(printer))?;
        let command = CommandId::literal("test.printer.print");
        cx.command(command.clone(), "Print Lines", move |cx| {
            let numbered = (0..60).map(|n| TextLine::new(format!("line {n}"), Tone::Normal));
            let error = TextLine::styled(&ERROR.replace("error", "\x1b[31merror\x1b[0m"));
            lines.borrow_mut().extend(numbered.chain(error));
            cx.shell.show_view(view.clone());
            Ok(())
        })?;
        cx.key_binding(PRINT, command, None)
    }
}

#[gpui::test]
fn printed_lines_are_copied_searched_and_followed_to_their_places(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("note.txt");
    fs::write(&path, "one\ntwo words\nthree\n").unwrap();
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(PrinterModule(directory.path().to_owned()))
        .build();
    let platform = open_test_source(platform, &path);
    let mut driver = Headless::launch_sized(cx, platform, (1000, 700));
    let mut ui = Ui::new(&mut driver);
    let line = |row: usize| format!("view.test.printer.line.{row}");

    // The last lines are in view. A click on a place goes on in the editor.
    ui.click("doc.source").unwrap();
    ui.press(PRINT).unwrap();
    ui.expect_text(&line(60), ERROR).unwrap();
    // The page is known before the file was looked for.
    ui.expect_present("view.test.printer.place.60.1").unwrap();
    ui.click("view.test.printer.place.60.0").unwrap();
    ui.type_text("x").unwrap();
    ui.expect_text("doc.source", "two xwords").unwrap();
    ui.click("view.test.printer.place.60.1").unwrap();
    let page = driver.cx.opened_url();
    assert_eq!(page.as_deref(), Some("https://example.invalid/e1"));

    // Lines are selected with the keyboard and copied from the menu.
    let mut ui = Ui::new(&mut driver);
    ui.click(&line(59)).unwrap();
    ui.press("shift-home").unwrap();
    ui.expect_text(LINES, "line 59").unwrap();
    ui.press("shift-f10").unwrap();
    ui.click("context.text.copy").unwrap();
    let copied = (driver.cx.read_from_clipboard()).and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("line 59"));

    // Find searches the text that has the keyboard, and new lines leave the
    // match in view.
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-f").unwrap();
    ui.expect_text("view.test.printer.find.query", "line 59")
        .unwrap();
    ui.type_text("line 3").unwrap();
    ui.expect_text("view.test.printer.find.count", "1/11")
        .unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent("view.test.printer.find.query").unwrap();
    ui.expect_text(LINES, "line 3").unwrap();
    ui.press(PRINT).unwrap();
    ui.expect_text(LINES, "line 3").unwrap();
    ui.expect_present(&line(3)).unwrap();

    // They scroll into view while the caret is at the end. Enter opens the
    // place in the line of the caret.
    ui.press("ctrl-end").unwrap();
    ui.press(PRINT).unwrap();
    ui.expect_text(&line(182), ERROR).unwrap();
    ui.press("enter").unwrap();
    ui.type_text("y").unwrap();
    ui.expect_text("doc.source", "two yxwords").unwrap();

    // Escape goes back to the editor too.
    ui.click(&line(181)).unwrap();
    ui.press("escape").unwrap();
    ui.type_text("z").unwrap();
    ui.expect_text("doc.source", "two yzxwords").unwrap();
}

/// A source of the Output pane that has a line for each time its command failed.
struct ToolModule;

impl Module for ToolModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.tool", "Tool", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let (view, lines) = (ViewId::literal("test.tool"), Rc::default());
        let printer = Printer {
            lines: Rc::clone(&lines),
            folder: PathBuf::new(),
        };
        let place = ViewLocation::Output;
        cx.view(view.clone(), "Tool", place, 10, Rc::new(printer))?;
        let command = CommandId::literal("test.tool.fail");
        cx.command(command.clone(), "Fail", move |cx| {
            let line = TextLine::new("the tool failed", Tone::Error);
            lines.borrow_mut().push(line);
            cx.shell.output().append("the tool ran", Tone::Normal);
            cx.shell.show_view(view.clone());
            Ok(())
        })?;
        cx.key_binding(PRINT, command, None)
    }
}

#[gpui::test]
fn the_source_of_output_is_chosen_and_the_keyboard_stays_in_place(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("note.txt");
    fs::write(&path, "one\n").unwrap();
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(ToolModule)
        .build();
    let platform = open_test_source(platform, &path);
    let mut driver = Headless::launch_sized(cx, platform, (900, 780));
    let mut ui = Ui::new(&mut driver);
    const SOURCE: &str = "view.output.action.output.source";
    const TOOL_LINE: &str = "view.test.tool.line.0";
    const MESSAGE: &str = "view.output.messages.line.0";

    // The mouse chooses a source without text. What is typed then goes nowhere.
    ui.click("doc.source").unwrap();
    ui.expect_text(SOURCE, "Messages").unwrap();
    ui.click(SOURCE).unwrap();
    ui.click(&format!("{SOURCE}.test.tool")).unwrap();
    ui.expect_text(SOURCE, "Tool").unwrap();
    ui.expect_present("view.test.tool.empty").unwrap();
    ui.press("ctrl-4").unwrap();
    ui.expect_text(SOURCE, "Messages").unwrap();

    // A failure shows its source, and the keyboard stays in the editor.
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press(PRINT).unwrap();
    ui.expect_text(SOURCE, "Tool").unwrap();
    ui.expect_text(TOOL_LINE, "the tool failed").unwrap();
    ui.type_text("x").unwrap();
    let text = "xone";
    ui.expect_text("doc.source", text).unwrap();

    // It stays in the Output pane if it was there, and does not reach the document.
    ui.press("ctrl-4").unwrap();
    ui.expect_present(MESSAGE).unwrap();
    ui.expect_focused("view.output.messages.lines").unwrap();
    ui.press(PRINT).unwrap();
    ui.expect_focused("view.test.tool.lines").unwrap();
    ui.type_text("y").unwrap();
    ui.expect_text("doc.source", text).unwrap();

    // The keyboard chooses a source in the menu and in the command palette.
    ui.press("ctrl-shift-p").unwrap();
    ui.type_text("output source messages").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text(SOURCE, "Messages").unwrap();
    ui.expect_focused("view.output.messages.lines").unwrap();

    // The mouse does so with the keyboard in the pane, also for a source without text.
    ui.press("ctrl-l").unwrap();
    ui.expect_present("view.output.messages.empty").unwrap();
    ui.click(SOURCE).unwrap();
    ui.click(&format!("{SOURCE}.test.tool")).unwrap();
    ui.expect_focused("view.test.tool.lines").unwrap();
    ui.click(SOURCE).unwrap();
    ui.click(&format!("{SOURCE}.output.messages")).unwrap();
    ui.expect_present("view.output.messages.empty").unwrap();
    ui.type_text("z").unwrap();
    ui.expect_text("doc.source", text).unwrap();
}
