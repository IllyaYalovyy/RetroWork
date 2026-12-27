//! Find File, the navigation history and replacing in projects.

use super::*;

#[gpui::test]
fn matches_are_replaced_in_the_checked_lines_and_taken_back(cx: &mut TestAppContext) {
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
    fs::write(&path, "a needle, a needle\n").unwrap();
    fs::write(root.join("second.txt"), "needle\n").unwrap();
    let mut driver = Headless::launch(cx, demo_platform(Path::new("packages"), None));
    driver.files = Some(root);
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-o").unwrap();
    ui.choose_folder(Some(".")).unwrap();
    ui.expect_text_contains("status.message", "Opened").unwrap();

    let id = |part: &str| format!("view.finder.search.{part}");
    let (query, summary) = (id("field.query"), id("summary"));
    ui.press("ctrl-shift-h").unwrap();
    ui.expect_focused(&query).unwrap();
    // Enter waits for the lines of what was typed, and shows the first one.
    ui.type_text("needle").unwrap();
    ui.press("enter").unwrap();
    ui.expect_focused(&id("node.first.txt:1")).unwrap();
    ui.expect_text_contains("doc.position", "Ln 1, Col 3")
        .unwrap();
    ui.expect_text(&summary, "3 matches in 2 files").unwrap();

    ui.click(&id("field.replacement")).unwrap();
    ui.type_text("thread").unwrap();
    ui.click(&id("node.second.txt.check")).unwrap();
    ui.expect_text(&id("node.second.txt:1.check"), "off")
        .unwrap();
    ui.click(&id("button.replace")).unwrap();
    ui.expect_text(&summary, "Replaced 2 matches in 1 file")
        .unwrap();
    ui.expect_absent(&id("node.second.txt")).unwrap();
    // The file is open, so the new text is not saved yet.
    ui.expect_text_contains("doc.source", "a thread, a thread")
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "a needle, a needle\n");
    ui.click(&id("button.undo")).unwrap();
    ui.expect_text("status.message", "Took the replacement back in 1 file")
        .unwrap();
    ui.expect_text(&summary, "3 matches in 2 files").unwrap();
    ui.expect_text_contains("doc.source", "a needle, a needle")
        .unwrap();
}

#[gpui::test]
fn each_file_with_a_match_shows_it_in_the_same_tab(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let empty = "\n".repeat(200);
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(
            root.join(name),
            format!("{empty}{name} has a needle\n{empty}"),
        )
        .unwrap();
    }
    fs::write(root.join("open.txt"), "This file stays open.\n").unwrap();
    let mut driver = Headless::launch(cx, demo_platform(Path::new("packages"), None));
    let tab = |name: &str| format!("doc.tab.projects.source:{}", root.join(name).display());
    driver.files = Some(root.clone());
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-o").unwrap();
    ui.choose_folder(Some(".")).unwrap();
    ui.double_click("view.projects.files.node.p1/files/file:open.txt")
        .unwrap();
    ui.expect_text("doc.source", "This file stays open.")
        .unwrap();

    let field = "view.finder.search.field.files";
    ui.press("ctrl-shift-f").unwrap();
    let place = ui.visible(field).unwrap();
    ui.type_text("needle").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("view.finder.search.summary", "3 matches in 3 files")
        .unwrap();
    let moved = ui.visible(field).unwrap() != place;
    assert!(!moved, "the summary leaves the fields where they are");
    for (index, name) in ["a.txt", "b.txt", "c.txt"].into_iter().enumerate() {
        if index > 0 {
            ui.press("down").unwrap();
            ui.press("down").unwrap();
        }
        ui.expect_text("doc.source", &format!("{name} has a needle"))
            .unwrap();
        ui.expect_present("doc.gutter.201").unwrap();
        ui.expect_selected(&tab(name), true).unwrap();
    }
    ui.expect_present(&tab("open.txt")).unwrap();
    ui.expect_absent(&tab("a.txt")).unwrap();
    ui.expect_absent(&tab("b.txt")).unwrap();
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

#[gpui::test]
fn an_empty_window_offers_what_to_begin_with(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let mut driver = finder_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.start.find-file", "Ctrl+P").unwrap();
    for _ in 0..2 {
        ui.click("menu.file").unwrap();
        ui.click("menu.file.close-project").unwrap();
    }

    // Without a project there is nothing to search, but those used before are at
    // hand, the last one first.
    ui.expect_absent("doc.start.find-file").unwrap();
    ui.expect_text("doc.start.open-folder", "Ctrl+O").unwrap();
    let beta = folder.path().join("finder-beta");
    ui.expect_text("doc.start.recent-projects.0", &beta.to_string_lossy())
        .unwrap();
    ui.click("doc.start.recent-projects.0").unwrap();
    ui.click("doc.start.find-in-projects").unwrap();
    ui.expect_focused("view.finder.search.field.query").unwrap();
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
