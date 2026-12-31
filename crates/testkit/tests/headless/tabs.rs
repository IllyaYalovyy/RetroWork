//! Tabs that the pointer carries to another place, and the profiles that keep
//! where they are.

use std::time::Instant;

use retrowork_workbench::semantics::Role;

use super::*;

/// Drags the tab `id` to the position `to`.
fn carry(ui: &mut Ui<'_>, id: &str, to: (f32, f32)) {
    let from = middle(ui, id);
    ui.drag(from, to).unwrap();
}

/// Waits until the strip of tabs with `prefix` shows exactly `names`, from left
/// to right.
fn expect_tabs(ui: &mut Ui<'_>, prefix: &str, names: &[&str]) {
    let shown = |frame: &UiSnapshot| {
        let mut tabs: Vec<_> = (frame.with_prefix(prefix).into_iter())
            .filter(|tab| tab.role == Role::Tab)
            .collect();
        tabs.sort_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x));
        tabs.iter()
            .map(|tab| tab.label.as_str())
            .eq(names.iter().copied())
    };
    ui.wait_for(&format!("the tabs {names:?}"), shown).unwrap();
}

#[gpui::test]
fn panels_go_where_their_tabs_are_let_go(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);

    // The hidden right dock has a place while a panel is carried.
    ui.expect_absent("dock.right").unwrap();
    carry(&mut ui, "dock.bottom.tab.projects.problems", (1370., 300.));
    expect_tabs(&mut ui, "dock.right.tab.", &["Problems"]);
    ui.expect_absent("dock.right.target").unwrap();

    // Onto another tab, onto a dock's content, and into the lower left pane.
    let outline = middle(&mut ui, "dock.left-lower.tab.language-server.outline");
    carry(&mut ui, "dock.right.tab.projects.problems", outline);
    expect_tabs(&mut ui, "dock.left-lower.tab.", &["Problems", "Outline"]);
    ui.expect_absent("dock.right").unwrap();
    let below = middle(&mut ui, "dock.bottom");
    carry(
        &mut ui,
        "dock.left-lower.tab.language-server.outline",
        below,
    );
    ui.expect_selected("dock.bottom.tab.language-server.outline", true)
        .unwrap();

    // The menu of a tab moves it too, and Reset Layout undoes everything.
    ui.right_click("dock.left-lower.tab.projects.problems")
        .unwrap();
    ui.click("context.panel.move-left").unwrap();
    ui.expect_selected("dock.left.tab.projects.problems", true)
        .unwrap();
    ui.expect_absent("dock.left-lower").unwrap();
    ui.press("ctrl-0").unwrap();
    expect_tabs(&mut ui, "dock.left-lower.tab.", &["Outline"]);
    ui.visible("dock.bottom.tab.projects.problems").unwrap();
}

#[gpui::test]
fn documents_go_where_their_tabs_are_let_go(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    for name in ["a.txt", "b.txt"] {
        ui.double_click(&row(name)).unwrap();
    }
    expect_tabs(&mut ui, "doc.tab.", &["a.txt", "b.txt"]);
    let tab = |ui: &mut Ui<'_>, group: &str, name: &str| {
        let frame = ui.wait_for("the tabs", |_| true).unwrap();
        let tabs = frame.with_prefix(&format!("{group}.tab."));
        let found = tabs.iter().find(|tab| tab.id.ends_with(name)).unwrap();
        found.id.clone()
    };

    // In front of another tab.
    let (a, b) = (tab(&mut ui, "doc", "a.txt"), tab(&mut ui, "doc", "b.txt"));
    let first = middle(&mut ui, &a);
    carry(&mut ui, &b, first);
    expect_tabs(&mut ui, "doc.tab.", &["b.txt", "a.txt"]);

    // Beside the text, which makes a second group, and back.
    let group = ui.visible("doc.group").unwrap().bounds;
    let right = (group.x + group.width - 40., group.y + 200.);
    carry(&mut ui, &b, right);
    expect_tabs(&mut ui, "doc.tab.", &["a.txt"]);
    expect_tabs(&mut ui, "doc2.tab.", &["b.txt"]);
    ui.type_text("My ").unwrap();
    ui.expect_text("doc2.source", "My new text of b.txt")
        .unwrap();
    let first = middle(&mut ui, "doc.group");
    let moved = tab(&mut ui, "doc2", "b.txt");
    carry(&mut ui, &moved, first);
    expect_tabs(&mut ui, "doc.tab.", &["a.txt", "b.txt *"]);
    ui.expect_absent("doc2.group").unwrap();
}

#[gpui::test]
fn a_pinned_tab_stays_and_a_list_has_all_of_them(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.click(&row("sub")).unwrap();
    for name in ["a.txt", "b.txt", "sub/c.txt"] {
        ui.double_click(&row(name)).unwrap();
    }
    let source = |name: &str| format!("projects.source:{}", root.join(name).display());

    let c = format!("doc.tab.{}", source("sub/c.txt"));
    ui.right_click(&c).unwrap();
    ui.click("context.tab.pin-tab").unwrap();
    expect_tabs(&mut ui, "doc.tab.", &["c.txt", "a.txt", "b.txt"]);

    ui.click("doc.tabs").unwrap();
    ui.click(&format!("doc.tabs.{}", source("a.txt"))).unwrap();
    ui.expect_text("doc.source", "new text of a.txt").unwrap();
    ui.type_text("My ").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.press("ctrl-pagedown").unwrap();
    ui.expect_text("doc.source", "new text of b.txt").unwrap();

    ui.click("menu.file").unwrap();
    ui.click("menu.file.close-others").unwrap();
    expect_tabs(&mut ui, "doc.tab.", &["c.txt", "b.txt"]);
    ui.click(&format!("{c}.unpin")).unwrap();
    ui.expect_present(&format!("{c}.close")).unwrap();
}

#[gpui::test]
fn the_keyboard_goes_through_the_tabs(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.click(&row("sub")).unwrap();
    for name in ["a.txt", "b.txt", "sub/c.txt"] {
        ui.double_click(&row(name)).unwrap();
    }
    expect_tabs(&mut ui, "doc.tab.", &["a.txt", "b.txt", "c.txt"]);

    // A quick press goes to and fro between the two that were used last.
    ui.press("ctrl-tab").unwrap();
    ui.expect_text("doc.source", "new text of b.txt").unwrap();
    ui.press("ctrl-tab").unwrap();
    ui.expect_text("doc.source", "text of sub/c.txt").unwrap();

    // While Ctrl is held it goes on, with a list of the tabs.
    driver.hold(Modifiers::control());
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-tab").unwrap();
    ui.press("ctrl-tab").unwrap();
    let wait = Duration::from_millis(200);
    driver.cx.executor().advance_clock(wait);
    let mut ui = Ui::new(&mut driver);
    for (index, name) in ["c.txt", "b.txt", "a.txt"].iter().enumerate() {
        let used = ui.visible(&format!("tabs.used.{index}")).unwrap();
        assert_eq!((used.label.as_str(), used.selected), (*name, index == 2));
    }
    driver.hold(Modifiers::none());
    let mut ui = Ui::new(&mut driver);
    ui.expect_absent("tabs.used.0").unwrap();
    ui.expect_text("doc.source", "new text of a.txt").unwrap();

    // Neighbours, and the place of the tab itself.
    ui.press("ctrl-pageup").unwrap();
    ui.expect_text("doc.source", "text of sub/c.txt").unwrap();
    ui.press("ctrl-pagedown").unwrap();
    ui.expect_text("doc.source", "new text of a.txt").unwrap();
    ui.press("ctrl-shift-pagedown").unwrap();
    expect_tabs(&mut ui, "doc.tab.", &["b.txt", "a.txt", "c.txt"]);

    // Closing goes back to the tab used before, and the closed one returns with
    // its caret.
    ui.press("end").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.expect_text("doc.source", "text of sub/c.txt").unwrap();
    ui.press("ctrl-alt-shift-t").unwrap();
    expect_tabs(&mut ui, "doc.tab.", &["b.txt", "c.txt", "a.txt"]);
    ui.type_text("!").unwrap();
    ui.expect_text("doc.source", "new text of a.txt!").unwrap();

    // What is not saved stays open.
    let front = ui.wait_for("the tabs", |_| true).unwrap();
    let front = (front.with_prefix("doc.tab.").into_iter())
        .find(|tab| tab.label == "a.txt *")
        .unwrap();
    ui.right_click(&front.id).unwrap();
    ui.click("context.tab.close-all").unwrap();
    expect_tabs(&mut ui, "doc.tab.", &["a.txt *"]);
    ui.expect_text_contains("status.message", "Closed 2 documents")
        .unwrap();
}

#[gpui::test]
fn a_profile_brings_its_panels_and_buttons(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    let profile = "toolbar.profile";
    ui.expect_text(profile, "Editing").unwrap();
    ui.expect_selected("dock.left.tab.projects.files", true)
        .unwrap();
    ui.expect_absent("toolbar.git.commit").unwrap();

    // Git has the changes in front, its buttons, and the room of the bottom.
    ui.click(profile).unwrap();
    ui.click("toolbar.profile.git").unwrap();
    ui.expect_text(profile, "Git").unwrap();
    ui.expect_selected("dock.left.tab.git.changes", true)
        .unwrap();
    ui.visible("toolbar.git.commit").unwrap();
    ui.expect_absent("dock.bottom").unwrap();

    // The menu of the toolbar takes the buttons away, for this profile only.
    ui.right_click("toolbar.review").unwrap();
    ui.click("context.toolbar.buttons.git").unwrap();
    ui.expect_absent("toolbar.git.commit").unwrap();

    // A profile of one's own starts as what is on screen.
    ui.click(profile).unwrap();
    ui.expect_absent("toolbar.profile.view.delete-profile")
        .unwrap();
    ui.click("toolbar.profile.view.new-profile").unwrap();
    ui.expect_focused("dialog.profile.name").unwrap();
    ui.type_text("Mine").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text(profile, "Mine").unwrap();
    ui.press("ctrl-j").unwrap();
    ui.visible("dock.bottom").unwrap();
    ui.click(profile).unwrap();
    ui.click("toolbar.profile.git").unwrap();
    ui.expect_absent("dock.bottom").unwrap();
    ui.click(profile).unwrap();
    ui.click("toolbar.profile.editing").unwrap();
    ui.expect_selected("dock.left.tab.projects.files", true)
        .unwrap();
    ui.visible("dock.bottom").unwrap();

    ui.click(profile).unwrap();
    ui.click("toolbar.profile.Mine").unwrap();
    ui.click(profile).unwrap();
    ui.click("toolbar.profile.view.delete-profile").unwrap();
    ui.expect_text(profile, "Editing").unwrap();
    ui.click(profile).unwrap();
    ui.expect_absent("toolbar.profile.Mine").unwrap();
}

#[gpui::test]
fn the_toolbar_takes_buttons_of_ones_own(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);

    // A new group asks for its name and its first button.
    ui.right_click("toolbar.review").unwrap();
    ui.expect_absent("context.toolbar.delete-group").unwrap();
    ui.click("context.toolbar.new-group").unwrap();
    ui.expect_focused("dialog.button-group.name").unwrap();
    ui.type_text("Mine").unwrap();
    ui.press("enter").unwrap();
    ui.expect_focused("palette.query").unwrap();
    ui.type_text("Bottom Dock").unwrap();
    ui.press("enter").unwrap();
    ui.click("toolbar.own.1.0").unwrap();
    ui.expect_absent("dock.bottom").unwrap();

    // The palette adds more, and dragging changes their order.
    ui.press("ctrl-shift-p").unwrap();
    ui.type_text("Left Dock").unwrap();
    ui.press("alt-t").unwrap();
    ui.expect_text_contains("status.message", "Added Left Dock to Mine")
        .unwrap();
    ui.press("escape").unwrap();
    let first = middle(&mut ui, "toolbar.own.1.0");
    carry(&mut ui, "toolbar.own.1.1", first);
    let label = |ui: &mut Ui<'_>, id: &str| ui.visible(id).unwrap().label;
    assert_eq!(label(&mut ui, "toolbar.own.1.0"), "Left Dock");
    assert_eq!(label(&mut ui, "toolbar.own.1.1"), "Bottom Dock");

    // Its menu changes the group and the button under the pointer.
    ui.right_click("toolbar.own.1.1").unwrap();
    ui.click("context.toolbar.remove").unwrap();
    ui.expect_absent("toolbar.own.1.1").unwrap();
    ui.right_click("toolbar.own.1.0").unwrap();
    ui.click("context.toolbar.rename-group").unwrap();
    ui.expect_text("dialog.button-group.name", "Mine").unwrap();
    ui.type_text("Docks").unwrap();
    ui.press("enter").unwrap();
    ui.right_click("toolbar.own.1.0").unwrap();
    let shown = ui.visible("context.toolbar.buttons.own.1").unwrap();
    assert_eq!((shown.label.as_str(), shown.selected), ("Docks", true));
    ui.click("context.toolbar.delete-group").unwrap();
    ui.expect_absent("toolbar.own.1.0").unwrap();
}

/// Waits until `detail` stands behind the name on the tab `id`.
fn expect_detail(ui: &mut Ui<'_>, id: &str, detail: &str) {
    let detail = (!detail.is_empty()).then_some(detail);
    ui.wait_for(&format!("{detail:?} on the tab {id}"), |frame| {
        (frame.find(id)).is_some_and(|tab| tab.value.as_deref() == detail)
    })
    .unwrap();
}

#[gpui::test]
fn tabs_of_the_same_name_in_two_groups_name_their_projects(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut platform = Platform::builder()
        .user_settings(root.join("settings.toml"))
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .build();
    let mut opened = 0;
    let files = ["astro", "shop"].map(|project| {
        let source = root.join(project).join("src");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("lib.rs"), format!("// {project}\n")).unwrap();
        let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
        let args = serde_json::json!({ "directory": root.join(project) });
        platform.execute(&open, Some(&args)).unwrap();
        // One project is discovered at a time.
        opened += 1;
        let end = Instant::now() + Duration::from_secs(60);
        while platform.shell().named_folders().folders.len() < opened {
            assert!(Instant::now() < end, "{project} does not open");
            platform.pump();
            platform.wait(Duration::from_millis(10));
        }
        source.join("lib.rs").display().to_string()
    });
    let mut driver = Headless::launch_sized(cx, platform, (1400, 900));
    let mut ui = Ui::new(&mut driver);
    ui.click("view.projects.files.node.p1/files/file:src")
        .unwrap();
    ui.double_click("view.projects.files.node.p1/files/file:src/lib.rs")
        .unwrap();
    let [astro, shop] = files.map(|file| (format!("projects.source:{file}"), file));
    let first = format!("doc.tab.{}", astro.0);
    // Alone, the name is enough.
    expect_detail(&mut ui, &first, "");

    ui.click("view.projects.files.node.p2/files/file:src")
        .unwrap();
    ui.double_click("view.projects.files.node.p2/files/file:src/lib.rs")
        .unwrap();
    let group = ui.visible("doc.group").unwrap().bounds;
    let right = (group.x + group.width - 40., group.y + 200.);
    carry(&mut ui, &format!("doc.tab.{}", shop.0), right);
    let second = format!("doc2.tab.{}", shop.0);
    expect_detail(&mut ui, &first, "astro");
    expect_detail(&mut ui, &second, "shop");
    ui.expect_tooltip(&second, &format!("shop\n{}", shop.1))
        .unwrap();
}

#[gpui::test]
fn a_project_takes_its_tabs_along_and_brings_them_back(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut driver = search::finder_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    let file =
        |project: u8, name: &str| format!("view.projects.files.node.p{project}/files/file:{name}");
    ui.click(&file(2, "src")).unwrap();
    ui.double_click(&file(1, "ignored.rs")).unwrap();
    ui.double_click(&file(2, "src/reader.rs")).unwrap();
    ui.click(&file(1, "src")).unwrap();
    ui.double_click(&file(1, "src/reader.rs")).unwrap();
    ui.expect_text("doc.source", "alpha source").unwrap();
    ui.type_text("new ").unwrap();
    let both = ["ignored.rs", "reader.rs", "reader.rs *"];
    expect_tabs(&mut ui, "doc.tab.", &both);

    let close = |ui: &mut Ui<'_>| {
        ui.click("menu.file").unwrap();
        ui.click("menu.file.close-project").unwrap();
        ui.expect_text_contains("dialog.close-project.message", "src/reader.rs")
            .unwrap();
    };
    close(&mut ui);
    ui.press("escape").unwrap();
    ui.expect_absent("dialog.close-project.message").unwrap();
    expect_tabs(&mut ui, "doc.tab.", &both);
    close(&mut ui);
    ui.press("enter").unwrap();
    expect_tabs(&mut ui, "doc.tab.", &["reader.rs"]);
    ui.expect_text("doc.source", "beta source").unwrap();

    ui.click("menu.file").unwrap();
    ui.click("menu.file.recent-projects").unwrap();
    // The project that was opened last is the first one.
    ui.click("menu.file.recent-projects.1").unwrap();
    expect_tabs(
        &mut ui,
        "doc.tab.",
        &["reader.rs", "ignored.rs", "reader.rs"],
    );
    ui.expect_text("doc.source", "new alpha source").unwrap();
    ui.expect_text_contains("doc.position", "Ln 1, Col 5")
        .unwrap();
}
