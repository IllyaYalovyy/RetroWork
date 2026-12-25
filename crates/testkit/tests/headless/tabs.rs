//! Tabs that the pointer carries to another place, and the profiles that keep
//! where they are.

use super::{
    sidebar::{project_window, row},
    *,
};

/// The middle of the element `id`.
fn middle(ui: &mut Ui<'_>, id: &str) -> (f32, f32) {
    let bounds = ui.visible(id).unwrap().bounds;
    (bounds.x + bounds.width / 2., bounds.y + bounds.height / 2.)
}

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
            .filter(|tab| !tab.id.ends_with(".close"))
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
