//! Find File, the navigation history and the preview of project
//! replacements.

use super::*;

#[gpui::test]
fn project_replacement_preview_operates_the_checklist_and_diff(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    retrowork_projects::config::ProjectConfig::new(
        "replacement".into(),
        "projects.files".into(),
        Vec::new(),
    )
    .create(&root)
    .unwrap();
    let path = root.join("first.txt");
    fs::write(&path, "needle needle\n").unwrap();
    fs::write(root.join("second.txt"), "needle\n").unwrap();
    let mut driver = Headless::launch(cx, demo_platform(Path::new("packages"), None));
    driver.files = Some(root);
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-o").unwrap();
    ui.choose_folder(Some(".")).unwrap();
    ui.expect_text_contains("status.message", "Opened").unwrap();

    ui.press("ctrl-shift-h").unwrap();
    ui.expect_focused("doc.project-search.query").unwrap();
    ui.type_text("needle").unwrap();
    ui.click("doc.project-replace.text").unwrap();
    ui.type_text("thread").unwrap();
    ui.click("doc.project-replace.preview").unwrap();
    ui.expect_text_contains("doc.project-replace.match.1", "needle\" → \"thread")
        .unwrap();
    ui.click("doc.project-search.include").unwrap();
    ui.type_text("first.txt").unwrap();
    ui.expect_absent("doc.project-replace.apply").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("doc.project-search.summary", "2 matches in 1 file")
        .unwrap();
    ui.expect_absent("doc.project-replace.file.3").unwrap();
    ui.click("doc.project-search.include").unwrap();
    ui.press("ctrl-a").unwrap();
    ui.press("backspace").unwrap();
    ui.expect_absent("doc.project-replace.apply").unwrap();
    ui.click("doc.project-replace.preview").unwrap();
    let diff = "doc.project-replace.diff.first.txt";
    for collapsed in [true, false] {
        let header = ui.visible(diff).unwrap().bounds;
        ui.click_at(header.x - 15., header.center().1).unwrap();
        ui.expect_selected(diff, collapsed).unwrap();
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), "needle needle\n");
    ui.click("doc.project-replace.cancel").unwrap();
    ui.expect_absent("doc.project-replace.apply").unwrap();
    ui.expect_focused("doc.project-replace.text").unwrap();
    let mark = ui.trace_mark().unwrap();
    ui.press("ctrl-shift-h").unwrap();
    ui.expect_trace(mark, &[("ui.activate", "key.ctrl-shift-h")])
        .unwrap();
    ui.press("enter").unwrap();
    ui.click("doc.project-replace.match.2").unwrap();
    ui.expect_selected("doc.project-replace.match.2", false)
        .unwrap();
    ui.click("doc.project-replace.file.3").unwrap();
    ui.expect_selected("doc.project-replace.match.4", false)
        .unwrap();
    scenarios::confirm_project_replacement(&mut ui).unwrap();
    ui.expect_text("status.message", "Applied project replacement in 1 file")
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "thread needle\n");
    ui.click("menu.edit").unwrap();
    ui.click("menu.edit.undo-project-replacement").unwrap();
    ui.expect_text("status.message", "Undid project replacement in 1 file")
        .unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "needle needle\n");
}

/// A window with the finder fixture projects `alpha` and `beta` already open,
/// copied into `folder`.
fn finder_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let fixtures = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/projects"
    ));
    let mut platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_file_finder::FileFinderModule)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    for (opened, name) in ["finder-alpha", "finder-beta"].into_iter().enumerate() {
        copy_dir(&fixtures.join(name), &folder.join(name));
        if name == "finder-alpha" {
            // Its ignore rule keeps this file out of version control.
            let ignored = folder.join(name).join("ignored.rs");
            fs::write(&ignored, "ignored source\n").unwrap();
            assert!(ignored.is_file());
        }
        let directory = serde_json::json!({"directory": folder.join(name)});
        platform
            .execute(
                &CommandId::literal(retrowork_projects::COMMAND_OPEN),
                Some(&directory),
            )
            .unwrap();
        let workspace = platform
            .services()
            .get::<retrowork_projects::ProjectWorkspace>()
            .unwrap();
        while workspace.open_projects().len() <= opened {
            platform.wait(Duration::from_millis(20));
            platform.pump();
        }
    }
    Headless::launch(cx, platform)
}

#[gpui::test]
fn file_finder_workflow_runs_by_keyboard_menu_and_pointer(cx: &mut TestAppContext) {
    // The finder reads directories and matches on its own thread.
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut window = finder_window(cx, folder.path());
    if let Err(error) = scenarios::search_and_open_files(&mut Ui::new(&mut window)) {
        panic!("the file finder workflow failed: {error}");
    }
}

/// A window with the editor and the finder, with `alpha`'s and `beta`'s
/// readers made long enough to jump within.
fn history_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let mut window = finder_window(cx, folder);
    for name in ["alpha", "beta"] {
        let text: String = (1..=60)
            .map(|line| format!("{name} line {line}\n"))
            .collect();
        let reader = folder.join(format!("finder-{name}/src/reader.rs"));
        fs::write(reader, text).unwrap();
    }
    let mut ui = Ui::new(&mut window);
    scenarios::jump_between_readers(&mut ui).unwrap();
    window
}

#[gpui::test]
fn back_and_forward_walk_the_history_by_keyboard_and_menu(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut window = history_window(cx, folder.path());
    if let Err(error) = scenarios::walk_navigation_history(&mut Ui::new(&mut window)) {
        panic!("the navigation history workflow failed: {error}");
    }
}
