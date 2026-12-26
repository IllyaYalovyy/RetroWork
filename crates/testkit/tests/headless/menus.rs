//! The menu bar with the keyboard and the pointer.

use super::{
    sidebar::{project_window, row},
    *,
};

#[gpui::test]
fn the_menu_bar_works_from_the_keyboard(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.double_click(&row("a.txt")).unwrap();
    ui.expect_text("doc.source", "new text of a.txt").unwrap();
    ui.type_text("1").unwrap();
    ui.expect_text("doc.source", "1new text of a.txt").unwrap();

    // The first item of Edit takes the change back, and typing goes on.
    ui.press("alt-e").unwrap();
    ui.expect_selected("menu.edit", true).unwrap();
    ui.expect_text("menu.edit.undo", "Ctrl+Z").unwrap();
    ui.press("down").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent("menu.edit.undo").unwrap();
    ui.expect_text("doc.source", "new text of a.txt").unwrap();
    for (item, text) in [
        ("redo", "1new text of a.txt"),
        ("undo", "new text of a.txt"),
    ] {
        ui.click("menu.edit").unwrap();
        ui.click(&format!("menu.edit.{item}")).unwrap();
        ui.expect_text("doc.source", text).unwrap();
    }
    ui.click("menu.edit").unwrap();
    ui.click("menu.edit.select-all").unwrap();
    ui.type_text("all").unwrap();
    ui.expect_text("doc.source", "all").unwrap();

    // Left and Right go on to the menus beside it, the first after the last.
    ui.press("alt-e").unwrap();
    for (key, menu) in [("left", "file"), ("left", "help"), ("right", "file")] {
        ui.press(key).unwrap();
        ui.expect_selected(&format!("menu.{menu}"), true).unwrap();
    }
    ui.press("escape").unwrap();
    ui.expect_selected("menu.file", false).unwrap();
    ui.expect_focused("doc.source").unwrap();
}

#[gpui::test]
fn a_submenu_opens_beside_its_row(cx: &mut TestAppContext) {
    const ITEM: &str = "menu.window.show-on-right";
    const CHOICES: &str = "menu.window.show-on-right.";
    const DOCK: &str = "menu.window.toggle-left-dock";
    let packages = sample_packages();
    let platform = demo_platform(packages.path(), None);
    let inbox = platform.services().inbox().clone();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click(SOURCE_AUTH).unwrap();
    ui.press("ctrl-f").unwrap();
    ui.expect_focused("doc.filter").unwrap();
    let open = |ui: &mut Ui<'_>| {
        ui.click("menu.window").unwrap();
        ui.click(ITEM).unwrap();
        ui.expect_present(&format!("{CHOICES}output")).unwrap();
    };

    // Escape and a click elsewhere close it together with its menu.
    open(&mut ui);
    ui.press("escape").unwrap();
    ui.expect_count(ITEM, 0).unwrap();
    ui.expect_focused("doc.filter").unwrap();
    open(&mut ui);
    let (width, _) = ui.window_size().unwrap();
    ui.click_at(width - 40., 300.).unwrap();
    ui.expect_count(ITEM, 0).unwrap();
    ui.expect_absent("dock.right").unwrap();
    ui.expect_focused("doc.filter").unwrap();

    // It stays open while a module hides a dock. The menu shows that after the
    // user has left the submenu.
    let hide = |dock| {
        let hide = Box::new(move |cx: &mut CommandContext<'_>| {
            cx.shell.set_dock_visible(dock, false);
        });
        inbox.try_post(hide).unwrap();
    };
    open(&mut ui);
    hide(ViewLocation::Left);
    ui.expect_absent("dock.left").unwrap();
    ui.expect_present(&format!("{CHOICES}output")).unwrap();
    ui.expect_selected(DOCK, true).unwrap();
    ui.point_at(DOCK).unwrap();
    ui.expect_selected(DOCK, false).unwrap();
    ui.expect_count(CHOICES, 0).unwrap();
    ui.press("escape").unwrap();

    // Nor does such a change lose the row that an arrow key went to.
    ui.press("alt-w").unwrap();
    ui.press("down").unwrap();
    hide(ViewLocation::Bottom);
    ui.expect_absent("dock.bottom").unwrap();
    ui.press("enter").unwrap();
    ui.expect_present("dock.left").unwrap();

    // The arrow keys lead into it, to the first view.
    open(&mut ui);
    let choices = ui.wait_for("the choices", |_| true).unwrap();
    let first = choices.with_prefix(CHOICES)[0].id.replace(CHOICES, "");
    ui.press("right").unwrap();
    ui.press("enter").unwrap();
    ui.expect_count(ITEM, 0).unwrap();
    ui.expect_selected(&format!("dock.right.tab.{first}"), true)
        .unwrap();
    ui.expect_focused("doc.filter").unwrap();
}
