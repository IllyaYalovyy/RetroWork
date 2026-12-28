//! The project trees and the list of changes: looking through files, working
//! with them, and choosing what a commit contains.

use super::{tabs::middle, *};
use retrowork_testkit::scenarios::git_fixture;

const FILE: &str = "view.projects.files.node.p1/files/file:";
const FILES: &str = "view.projects.files.action.projects";
const CHANGES: &str = "view.git.changes";

pub(super) fn row(file: &str) -> String {
    format!("{FILE}{file}")
}

/// Commits a few files in `root`, changes some, and opens the folder.
pub(super) fn project_window(cx: &mut TestAppContext, root: &Path) -> Headless {
    fs::create_dir(root.join("sub")).unwrap();
    for name in ["a.txt", "b.txt", "sub/c.txt"] {
        fs::write(root.join(name), format!("text of {name}\n")).unwrap();
    }
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "fixture@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["add", "."],
        &["commit", "-m", "Base"],
    ] {
        git_fixture(root, args).unwrap();
    }
    for name in ["a.txt", "b.txt"] {
        fs::write(root.join(name), format!("new text of {name}\n")).unwrap();
    }
    // Places that neither the files nor the changes show.
    let history = Some(root.join(".git/history"));
    let mut platform = Platform::builder()
        .user_settings(root.join(".git/retrowork.toml"))
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .module(retrowork_local_history::LocalHistoryModule::with_folder(
            history,
        ))
        // It has another use for F2, which must not get in the way.
        .module(retrowork_language_server::LanguageServerModule)
        .build();
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let mut driver = Headless::launch_sized(cx, platform, (1400, 900));
    driver.files = Some(root.to_owned());
    driver
}

/// The row of a changed file.
fn changed(root: &Path, file: &str) -> String {
    let root = root.to_str().unwrap();
    let length = root.len() + "file:".len();
    format!("{CHANGES}.node.change:{length}:file:{root}:file:{file}")
}

/// Waits until exactly the files called `names` have a tab, in this order.
fn expect_tabs(ui: &mut Ui<'_>, names: &[&str]) {
    let shown = |frame: &UiSnapshot| {
        let tabs = frame.with_prefix("doc.tab.");
        let files = tabs.iter().filter_map(|tab| tab.id.rsplit_once('/'));
        files
            .map(|(_, name)| name)
            .filter(|name| !name.ends_with(".close"))
            .eq(names.iter().copied())
    };
    ui.wait_for(&format!("the tabs {names:?}"), shown).unwrap();
}

#[gpui::test]
fn files_are_looked_through_in_one_tab(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);

    // Each file that is looked at takes the place of the one before, and the
    // keyboard stays in the tree.
    ui.click(&row("a.txt")).unwrap();
    expect_tabs(&mut ui, &["a.txt"]);
    ui.press("down").unwrap();
    ui.expect_focused(&row("b.txt")).unwrap();
    ui.press("space").unwrap();
    expect_tabs(&mut ui, &["b.txt"]);
    ui.expect_focused(&row("b.txt")).unwrap();
    ui.expect_text("doc.source", "new text of b.txt").unwrap();

    // Enter opens the file to work in it, and typing goes there.
    ui.press("enter").unwrap();
    ui.type_text("My ").unwrap();
    ui.expect_text("doc.source", "My new text of b.txt")
        .unwrap();
    ui.click(&row("a.txt")).unwrap();
    expect_tabs(&mut ui, &["b.txt", "a.txt"]);
    // So does a double click, and one on the tab keeps it as well.
    ui.click(&row("sub")).unwrap();
    ui.double_click(&row("sub/c.txt")).unwrap();
    expect_tabs(&mut ui, &["b.txt", "c.txt"]);
    ui.click(&row("a.txt")).unwrap();
    expect_tabs(&mut ui, &["b.txt", "c.txt", "a.txt"]);

    // Closed folders open again for the file of the editor.
    ui.click(&format!("{FILES}.collapse-all")).unwrap();
    ui.expect_absent(&row("sub/c.txt")).unwrap();
    ui.press("ctrl-w").unwrap();
    expect_tabs(&mut ui, &["b.txt", "c.txt"]);
    ui.press("alt-f1").unwrap();
    ui.expect_selected(&row("sub/c.txt"), true).unwrap();
    ui.expect_focused(&row("sub/c.txt")).unwrap();
}

#[gpui::test]
fn a_file_is_found_by_typing_in_the_tree(cx: &mut TestAppContext) {
    const TYPED: &str = "view.projects.files.typed";
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.click(&row("a.txt")).unwrap();
    ui.expect_absent(&row("sub/c.txt")).unwrap();

    // Files in closed folders are found, too. With Escape all rows are back,
    // and the folder is open.
    ui.type_text("C.t").unwrap();
    ui.expect_text(TYPED, "C.t").unwrap();
    ui.expect_focused(&row("sub/c.txt")).unwrap();
    ui.expect_absent(&row("a.txt")).unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent(TYPED).unwrap();
    ui.visible(&row("a.txt")).unwrap();
    ui.expect_focused(&row("sub/c.txt")).unwrap();

    // The arrows go from match to match, and Enter opens a file.
    ui.type_text(".txt").unwrap();
    ui.press("home").unwrap();
    ui.press("end").unwrap();
    ui.expect_focused(&row("b.txt")).unwrap();
    ui.press("up").unwrap();
    ui.expect_focused(&row("a.txt")).unwrap();
    ui.press("enter").unwrap();
    expect_tabs(&mut ui, &["a.txt"]);
    ui.expect_absent(TYPED).unwrap();
    ui.type_text("My ").unwrap();
    ui.expect_text("doc.source", "My new text of a.txt")
        .unwrap();

    // The keys of the menu are about the row that was found.
    ui.click(&row("a.txt")).unwrap();
    ui.type_text("b").unwrap();
    ui.press("f2").unwrap();
    ui.expect_text("dialog.rename-file.name", "b.txt").unwrap();
    ui.press("escape").unwrap();
    ui.expect_focused(&row("b.txt")).unwrap();
    ui.press("backspace").unwrap();
    ui.expect_absent(TYPED).unwrap();
    ui.visible(&row("sub")).unwrap();
}

#[gpui::test]
fn files_are_made_renamed_and_deleted_in_the_tree(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);

    // The name can lead through a new folder. The file opens at once.
    ui.click(&row("a.txt")).unwrap();
    ui.click(&format!("{FILES}.new-file")).unwrap();
    ui.expect_focused("dialog.new-file.name").unwrap();
    ui.type_text("deep/new.txt").unwrap();
    ui.press("enter").unwrap();
    ui.expect_selected(&row("deep/new.txt"), true).unwrap();
    ui.expect_file("deep/new.txt", "").unwrap();
    ui.type_text("x").unwrap();
    ui.expect_text("doc.source", "x").unwrap();

    // Keys of the menu work on the selected row while the tree has the
    // keyboard. A name that is taken comes back with the reason.
    ui.click(&row("b.txt")).unwrap();
    ui.press("f2").unwrap();
    ui.expect_text("dialog.rename-file.name", "b.txt").unwrap();
    ui.type_text("a").unwrap();
    ui.press("enter").unwrap();
    ui.allowing(Duration::from_secs(10), |ui| {
        ui.expect_text("dialog.rename-file.problem", "a.txt exists already")
    })
    .unwrap();
    ui.type_text("renamed").unwrap();
    ui.press("enter").unwrap();
    ui.visible(&row("renamed.txt")).unwrap();
    ui.expect_absent(&row("b.txt")).unwrap();
    ui.expect_file("renamed.txt", "new text of b.txt\n")
        .unwrap();

    // The pointer carries it into a folder, and the open tab stays with it.
    ui.double_click(&row("renamed.txt")).unwrap();
    ui.type_text("My ").unwrap();
    let (from, to) = (
        middle(&mut ui, &row("renamed.txt")),
        middle(&mut ui, &row("sub")),
    );
    ui.drag(from, to).unwrap();
    ui.expect_present("dialog.move-file.message").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent(&row("renamed.txt")).unwrap();
    ui.expect_text("doc.source", "My new text of b.txt")
        .unwrap();
    ui.press("ctrl-s").unwrap();
    ui.expect_file("sub/renamed.txt", "My new text of b.txt\n")
        .unwrap();
    ui.click(&row("a.txt")).unwrap();
    ui.press("ctrl-c").unwrap();
    ui.expect_text_contains("status.message", "Copied").unwrap();
    ui.press("delete").unwrap();
    ui.expect_text_contains("dialog.delete-file.message", "to the trash")
        .unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent("dialog.delete-file.message").unwrap();
    ui.visible(&row("a.txt")).unwrap();
    ui.right_click(&row("a.txt")).unwrap();
    ui.click("context.tree.projects.files.open-containing-folder")
        .unwrap();
    let copied = driver.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), root.join("a.txt").to_str());
    let opened = driver.cx.opened_url().unwrap();
    assert_eq!(opened, format!("file://{}", root.display()));
}

#[gpui::test]
fn a_commit_has_the_checked_files_and_a_message_of_many_lines(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.click("dock.left.tab.git.changes").unwrap();
    let id = |file: &str| changed(&root, file);

    // The review follows the arrow keys, and Space presses the checkbox.
    ui.click(&id("a.txt")).unwrap();
    ui.expect_selected("doc.review.a.txt", true).unwrap();
    ui.press("down").unwrap();
    ui.expect_selected("doc.review.b.txt", true).unwrap();
    ui.press("space").unwrap();
    ui.expect_text(&format!("{}.check", id("b.txt")), "on")
        .unwrap();
    ui.click(&format!("{CHANGES}.input")).unwrap();
    ui.type_text("Say more").unwrap();
    ui.press("enter").unwrap();
    ui.type_text("in two lines").unwrap();
    ui.press("ctrl-enter").unwrap();
    ui.expect_absent(&id("b.txt")).unwrap();
    ui.visible(&id("a.txt")).unwrap();
    // The review goes on with the file that is left.
    ui.expect_absent("doc.review.b.txt").unwrap();
    ui.expect_selected("doc.review.a.txt", true).unwrap();
    ui.expect_text(&format!("{CHANGES}.input"), "").unwrap();
    let commit = git_fixture(&root, &["show", "--format=%B", "--name-only"]).unwrap();
    let lines: Vec<_> = commit.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(lines, ["Say more", "in two lines", "b.txt"]);
}

#[gpui::test]
fn branches_are_switched_and_made_from_one_list(cx: &mut TestAppContext) {
    const LIST: &str = "view.git.switch-branch.query";
    const NAME: &str = "dialog.new-branch.name";
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    git_fixture(&root, &["branch", "docs"]).unwrap();
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("status.git", "main").unwrap();
    // The list has the keyboard at once.
    ui.press("ctrl-alt-b").unwrap();
    ui.expect_focused(LIST).unwrap();
    ui.type_text("doc").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent(LIST).unwrap();
    ui.expect_text_contains("status.git", "docs").unwrap();

    // It leads to the question for a name when nothing matches.
    ui.press("ctrl-alt-b").unwrap();
    ui.type_text("new idea").unwrap();
    ui.expect_text(
        "view.git.switch-branch.empty",
        "No branch matches. Enter makes a new one",
    )
    .unwrap();
    ui.press("enter").unwrap();
    ui.expect_text(NAME, "new idea").unwrap();
    ui.expect_focused(NAME).unwrap();
    ui.expect_absent(LIST).unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("status.git", "new-idea").unwrap();
}

/// The line above a text says where the file and the caret are. A folder leads to its
/// row in Files, and a function to the ones beside it.
#[gpui::test]
fn the_line_above_a_text_leads_around(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap().join("shop");
    let code = "mod tests {\n    fn first() {\n        one();\n    }\n\n    const TWO: u8 = 2;\n\n    \
                fn third() {}\n}\n\nfn last() {}\n";
    fs::create_dir(&root).unwrap();
    fs::write(root.join("cart.rs"), code).unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.double_click(&row("cart.rs")).unwrap();
    let place = "shop › cart.rs › mod tests";
    ui.expect_text("doc.crumbs", place).unwrap();
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    ui.press("down").unwrap();
    let place = "shop › cart.rs › mod tests › fn first";
    ui.expect_text("doc.crumbs", place).unwrap();

    ui.click("doc.crumbs.code.1").unwrap();
    ui.expect_count("doc.crumbs.code.1.", 3).unwrap();
    ui.expect_selected("doc.crumbs.code.1.2", true).unwrap();
    ui.click("doc.crumbs.code.1.8").unwrap();
    ui.expect_text("status.position", "Ln 8, Col 5").unwrap();
    let place = "shop › cart.rs › mod tests › fn third";
    ui.expect_text("doc.crumbs", place).unwrap();
    ui.type_text("pub ").unwrap();
    ui.expect_text("doc.source", "    pub fn third() {}")
        .unwrap();

    ui.click(&row("sub")).unwrap();
    ui.double_click(&row("sub/c.txt")).unwrap();
    ui.expect_text("doc.crumbs", "shop › sub › c.txt").unwrap();
    ui.click("doc.crumbs.1").unwrap();
    ui.expect_focused(&row("sub")).unwrap();

    ui.click("menu.view").unwrap();
    ui.point_at("menu.view.text").unwrap();
    ui.click("menu.view.text.breadcrumbs").unwrap();
    ui.expect_absent("doc.crumbs").unwrap();
    let title = VisualTestContext::from_window(driver.window, &driver.cx).window_title();
    assert_eq!(title.as_deref(), Some("c.txt — shop"));
}

/// New lines end like those of the file, a file in another encoding is shown, and one
/// that is no text goes to another program.
#[gpui::test]
fn unusual_files_are_edited_shown_or_handed_on(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    for (name, bytes) in [
        ("windows.txt", &b"one\r\ntwo\r\n"[..]),
        ("prices.csv", b"caf\xe9\n"),
        ("logo.png", b"\x89PNG\0"),
    ] {
        fs::write(root.join(name), bytes).unwrap();
    }
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.double_click(&row("windows.txt")).unwrap();
    ui.expect_text("status.line-breaks", "CRLF").unwrap();
    ui.press("end").unwrap();
    ui.press("enter").unwrap();
    ui.type_text("new").unwrap();
    ui.press("ctrl-s").unwrap();
    ui.expect_file("windows.txt", "one\r\nnew\r\ntwo\r\n")
        .unwrap();
    ui.click("status.line-breaks").unwrap();
    ui.click("menu.line-breaks.lf").unwrap();
    ui.expect_absent("status.line-breaks").unwrap();
    ui.expect_text("status.position", "Ln 2, Col 4").unwrap();
    ui.press("ctrl-s").unwrap();
    ui.expect_file("windows.txt", "one\nnew\ntwo\n").unwrap();

    ui.click(&row("prices.csv")).unwrap();
    ui.expect_text("doc.source", "café").unwrap();
    ui.expect_text_contains("doc.notice", "windows-1252")
        .unwrap();
    // The menu has only what can be done with such a text.
    ui.right_click("doc.source").unwrap();
    ui.expect_present("context.editor.copy").unwrap();
    ui.expect_absent("context.editor.paste").unwrap();
    ui.expect_absent("context.editor.definition").unwrap();
    ui.press("escape").unwrap();
    ui.click(&row("logo.png")).unwrap();
    ui.expect_text("doc.refusal", "Cannot open logo.png: it is not text")
        .unwrap();
    ui.expect_absent("status.position").unwrap();
    ui.click("doc.refusal.button.open-outside").unwrap();
    let opened = driver.cx.opened_url().unwrap();
    assert!(opened.ends_with("/logo.png"), "{opened}");
}

#[gpui::test]
fn a_discarded_change_comes_back_from_the_local_history(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = project_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.click("dock.left.tab.git.changes").unwrap();
    ui.right_click(&changed(&root, "a.txt")).unwrap();
    ui.click("context.tree.git.changes.discard-file").unwrap();
    ui.click("dialog.git-discard.confirm").unwrap();
    ui.expect_file("a.txt", "text of a.txt\n").unwrap();

    ui.click("dock.left.tab.projects.files").unwrap();
    ui.right_click(&row("a.txt")).unwrap();
    ui.click("context.tree.projects.files.local-history")
        .unwrap();
    ui.expect_text_contains("doc.review.base", "Before")
        .unwrap();
    ui.expect_text("doc.review.a.txt", "Modified +1 −1")
        .unwrap();
    ui.click("doc.review.restore").unwrap();
    ui.expect_text("doc.review.a.txt", "Modified +0 −0 unsaved")
        .unwrap();
    ui.press("ctrl-s").unwrap();
    ui.expect_file("a.txt", "new text of a.txt\n").unwrap();
    ui.expect_text("doc.review.a.txt", "Unchanged +0 −0")
        .unwrap();
}
