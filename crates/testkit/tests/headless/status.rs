//! The status bar, and the tabs of the bottom dock.

use super::*;

/// Two toolbar buttons: one whose command says that it worked and one whose
/// command fails.
struct Reports;

impl Module for Reports {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.reports", "Reports", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let works = CommandId::literal("test.works");
        cx.command(works.clone(), "Work", |cx| {
            cx.shell.set_status("It works");
            Ok(())
        })?;
        cx.toolbar_item("test.works", "Work", None, works, None, 1)?;
        let fails = CommandId::literal("test.fails");
        cx.command(fails.clone(), "Fail", |_| {
            Err(CommandError::failed("no luck"))
        })?;
        cx.toolbar_item("test.fails", "Fail", None, fails, None, 2)
    }
}

#[gpui::test]
fn a_message_has_its_time_and_a_failure_stays_until_the_next_one(cx: &mut TestAppContext) {
    const MESSAGE: &str = "status.message";
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(Reports)
        .build();
    let mut driver = Headless::launch(cx, platform);
    let wait = |driver: &Headless| {
        let clock = driver.cx.executor();
        clock.advance_clock(Duration::from_secs(9));
    };
    let mut ui = Ui::new(&mut driver);
    ui.click("toolbar.test.works").unwrap();
    ui.expect_text(MESSAGE, "It works").unwrap();
    wait(&driver);
    let mut ui = Ui::new(&mut driver);
    ui.expect_absent(MESSAGE).unwrap();

    let failure = "Command `test.fails` failed: no luck";
    ui.press("ctrl-j").unwrap();
    ui.expect_absent("dock.bottom").unwrap();
    ui.click("toolbar.test.fails").unwrap();
    ui.expect_text(MESSAGE, failure).unwrap();
    wait(&driver);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text(MESSAGE, failure).unwrap();
    ui.click(MESSAGE).unwrap();
    ui.expect_selected("dock.bottom.tab.output", true).unwrap();
    ui.expect_output_contains(failure).unwrap();
}

#[gpui::test]
fn the_status_bar_follows_the_caret_and_goes_to_a_line(cx: &mut TestAppContext) {
    const POSITION: &str = "status.position";
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("main.rs");
    fs::write(&path, "fn main() {\n    let answer = 42;\n}\n").unwrap();
    let platform = open_test_source(build_platform(&Options::default()), &path);
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text(POSITION, "Ln 1, Col 1").unwrap();
    ui.expect_text("status.language", "Rust").unwrap();
    ui.expect_text("status.indentation", "Spaces: 4").unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("shift-down").unwrap();
    ui.expect_text(POSITION, "Ln 2, Col 1 (12 selected)")
        .unwrap();
    ui.click(POSITION).unwrap();
    ui.type_text("3").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text(POSITION, "Ln 3, Col 1").unwrap();
}

#[gpui::test]
fn bottom_tabs_close_and_come_back_from_the_list_of_panels(cx: &mut TestAppContext) {
    const TAB: &str = "dock.bottom.tab.logstats.statistics";
    const PANEL: &str = "dock.bottom.more.logstats.statistics";
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let mut ui = Ui::new(&mut driver);
    ui.click(TAB).unwrap();
    ui.expect_selected(TAB, true).unwrap();
    ui.click("dock.bottom.close").unwrap();
    ui.expect_absent(TAB).unwrap();

    ui.click("dock.bottom.more").unwrap();
    ui.expect_selected("dock.bottom.more.output", true).unwrap();
    ui.expect_selected(PANEL, false).unwrap();
    ui.click(PANEL).unwrap();
    ui.expect_selected(TAB, true).unwrap();

    ui.click("dock.bottom.hide").unwrap();
    ui.expect_absent("dock.bottom").unwrap();
}
