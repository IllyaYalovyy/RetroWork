//! Problems: finding them from the editor and reading everything their tool
//! said.

use super::*;
use retrowork_platform::{
    DiagnosticDetails, Severity, TextLine, TextPoint, document_session::Diagnostic,
};

const FIRST: &str = "view.projects.problems.row.0";
const SECOND: &str = "view.projects.problems.row.1";
const REPORT: &str = "view.projects.problems.report";

/// Finds two problems in the open document, as a language server does.
struct Checker;

impl Module for Checker {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.checker", "Checker", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let command = CommandId::literal("test.checker.run");
        cx.command(command.clone(), "Run Checker", |cx| {
            let document = cx.shell.active_document().expect("an open source");
            let session = document.provider.session().expect("a source");
            let problem = |severity, line, message: &str| Diagnostic {
                start: TextPoint::new(line, 5),
                end: TextPoint::new(line, 8),
                severity,
                message: message.into(),
                source: "checker".into(),
                details: std::sync::Arc::new(DiagnosticDetails {
                    rendered: TextLine::styled(&format!("{message}\n  | ^^^ in line {line}")),
                    ..DiagnosticDetails::default()
                }),
            };
            session.set_diagnostics(vec![
                problem(Severity::Error, 2, "mismatched types"),
                problem(Severity::Warning, 4, "unused words"),
            ]);
            Ok(())
        })?;
        cx.key_binding("ctrl-alt-shift-y", command, None)
    }
}

#[gpui::test]
fn a_problem_is_found_from_the_editor_and_read_in_full(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("note.txt");
    fs::write(&path, "one\ntwo bad words\nthree\nthe odd words\n").unwrap();
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(Checker)
        .build();
    let platform = open_test_source(platform, &path);
    let mut driver = Headless::launch_sized(cx, platform, (1400, 900));
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("ctrl-alt-shift-y").unwrap();

    // A key goes to the next problem, and the status bar says what it is.
    ui.press("ctrl-.").unwrap();
    ui.expect_text("doc.source", "two bad words").unwrap();
    ui.expect_text("status.problem", "mismatched types")
        .unwrap();
    // A click there shows everything the tool printed, beside the list.
    ui.click("status.problem").unwrap();
    ui.expect_selected(FIRST, true).unwrap();
    ui.expect_text_contains(REPORT, "^^^ in line 2").unwrap();

    // The list shows the report of each row, and Enter goes on in the text.
    ui.click(SECOND).unwrap();
    ui.expect_text_contains(REPORT, "^^^ in line 4").unwrap();
    ui.press("enter").unwrap();
    ui.type_text("x").unwrap();
    ui.expect_text("doc.source", "the xodd words").unwrap();

    // The list follows the caret once it rests, and the keys that go through
    // the problems.
    ui.press_repeatedly("up", 2).unwrap();
    driver
        .cx
        .executor()
        .advance_clock(Duration::from_millis(500));
    let mut ui = Ui::new(&mut driver);
    ui.expect_selected(FIRST, true).unwrap();
    ui.press("ctrl->").unwrap();
    ui.expect_selected(SECOND, true).unwrap();
    ui.expect_text("doc.source", "the xodd words").unwrap();

    // A click on the tab gives the keyboard to the list.
    ui.click("dock.bottom.tab.projects.problems").unwrap();
    ui.press("up").unwrap();
    ui.expect_selected(FIRST, true).unwrap();
}
