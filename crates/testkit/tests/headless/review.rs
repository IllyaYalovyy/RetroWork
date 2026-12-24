//! The review of changed files: editing, staging and undoing in it.

use super::*;
use retrowork_platform::DocumentKind;
use retrowork_testkit::scenarios::git_fixture;

const FILE: &str = "doc.review.list.txt";

fn id(rest: &str) -> String {
    format!("{FILE}{rest}")
}

/// Commits files in `root`, changes them, and opens their review.
fn review_window(cx: &mut TestAppContext, root: &Path) -> Headless {
    cx.background_executor.allow_parking();
    let lines: Vec<_> = (1..=60).map(|line| format!("line {line}\n")).collect();
    let list = lines.concat();
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("list.txt", &list);
    write("other.txt", "one\ntwo\n");
    let identity = [
        "-c",
        "user.name=RetroWork",
        "-c",
        "user.email=test@example.invalid",
    ];
    for args in [&["init"][..], &["add", "."], &["commit", "-m", "Base"]] {
        git_fixture(root, &[&identity, args].concat()).unwrap();
    }
    // One line less, one other line, and a new file.
    write(
        "list.txt",
        &list
            .replace("line 5\n", "")
            .replace("line 40\n", "line forty\n"),
    );
    write("other.txt", "one\n2\n");
    write("added.txt", &lines.concat());
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(retrowork_projects::ProjectsModule::default())
        .build();
    let review = DocumentKind::literal("git.review");
    (platform.shell_mut()).open_document(review, root.to_string_lossy());
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch_sized(cx, platform, (1600, 900));
    driver.files = Some(root.to_owned());
    driver
}

/// The top of the control `id`.
fn top(ui: &mut Ui<'_>, id: &str) -> f32 {
    ui.visible(id).unwrap().visible.unwrap().y
}

#[gpui::test]
fn changes_are_edited_staged_and_undone_in_the_review(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    let staged = || git_fixture(&root, &["show", ":list.txt"]).unwrap();

    // It starts at its first file. The next one has the texts side by side.
    ui.expect_text("doc.review.summary", "3 files, +62 −3")
        .unwrap();
    ui.expect_text("doc.review.place", "1 of 4 changes")
        .unwrap();
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_text("doc.review.place", "2 of 4 changes")
        .unwrap();
    ui.expect_focused(&id(".source")).unwrap();
    ui.visible(&id(".old")).unwrap();
    let first = top(&mut ui, &id(".change.1.stage"));

    // Typing changes the file at once. The caret is on the row of its line.
    ui.press("ctrl-alt-j").unwrap();
    ui.expect_text("doc.review.place", "3 of 4 changes")
        .unwrap();
    let row = top(&mut ui, &id(".change.2.stage"));
    let caret = top(&mut ui, &id(".caret"));
    assert!((row - caret).abs() < 10., "caret at {caret}, row at {row}");
    ui.press("end").unwrap();
    ui.type_text("!").unwrap();
    ui.expect_text(FILE, "Modified +1 −2 unsaved").unwrap();
    ui.press("enter").unwrap();
    ui.type_text("more").unwrap();
    ui.expect_text(FILE, "Modified +2 −2 unsaved").unwrap();
    let grown = top(&mut ui, &id(".change.1.stage"));
    assert_eq!(first, grown, "the rows above stay where they are");

    // A click stages one change of what is on the screen, and saves it. The
    // keyboard stays in the text.
    ui.click(&id(".change.2.stage")).unwrap();
    ui.expect_text(&id(".change.2.stage"), "staged").unwrap();
    ui.expect_text(&id(".stage"), "partly staged").unwrap();
    ui.wait_for("the saved file", |frame| {
        frame.text(FILE) == Some("Modified +2 −2")
    })
    .unwrap();
    let mut only_second = String::new();
    for _ in 0..200 {
        only_second = staged();
        if only_second.contains("more") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(only_second.contains("line 5\n") && only_second.contains("line forty!\nmore\n"));
    ui.type_text("?").unwrap();
    ui.expect_text(&id(".change.2.stage"), "partly staged")
        .unwrap();

    // An undone change is a step for the editor's own undo.
    ui.click(&id(".change.1.revert")).unwrap();
    ui.expect_text("doc.review.place", "3 changes").unwrap();
    ui.press("ctrl-z").unwrap();
    ui.expect_text("doc.review.place", "2 of 4 changes")
        .unwrap();
}

#[gpui::test]
fn a_review_shows_and_hides_what_the_user_asks_for(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root);
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.review.place", "1 of 4 changes")
        .unwrap();

    // The wheel scrolls through all files.
    let other = "doc.review.other.txt";
    ui.expect_absent(other).unwrap();
    ui.scroll_at((800., 400.), 100).unwrap();
    ui.visible(other).unwrap();

    ui.press("ctrl-alt-pagedown").unwrap();
    let hidden = id(".hidden.9");
    ui.expect_text_contains(FILE, "Modified").unwrap();
    ui.click(&hidden).unwrap();
    ui.expect_absent(&hidden).unwrap();
    ui.click("doc.review.unchanged").unwrap();
    ui.expect_absent(&id(".hidden.44")).unwrap();
    ui.click("doc.review.unchanged").unwrap();
    ui.visible(&hidden).unwrap();

    // In one column the old lines have no editor of their own.
    ui.click("doc.review.sides").unwrap();
    ui.expect_absent(&id(".old")).unwrap();
    ui.click("doc.review.sides").unwrap();
    ui.visible(&id(".old")).unwrap();

    // A collapsed file stays so while the user goes past it.
    ui.click(&id(".toggle")).unwrap();
    ui.expect_absent(&hidden).unwrap();
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_focused("doc.review.other.txt.source").unwrap();
    ui.press("ctrl-alt-pageup").unwrap();
    ui.expect_selected(FILE, true).unwrap();
    ui.expect_absent(&hidden).unwrap();
    ui.click(&id(".toggle")).unwrap();
    ui.visible(&hidden).unwrap();

    // The file on its own, and back to where it was by closing its tab.
    ui.click(&id(".open")).unwrap();
    ui.expect_focused("doc.source").unwrap();
    ui.press("ctrl-w").unwrap();
    ui.expect_focused(&id(".source")).unwrap();
}
