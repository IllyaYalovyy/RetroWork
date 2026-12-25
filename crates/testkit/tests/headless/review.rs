//! The review of changed files: editing, staging and undoing in it.

use super::*;
use retrowork_platform::DocumentKind;
use retrowork_testkit::scenarios::git_fixture;

const FILE: &str = "doc.review.list.txt";

fn id(rest: &str) -> String {
    format!("{FILE}{rest}")
}

/// Runs Git commands in `root`.
fn git(root: &Path, commands: &[&[&str]]) {
    let identity = [
        "-c",
        "user.name=RetroWork",
        "-c",
        "user.email=test@example.invalid",
    ];
    for args in commands {
        git_fixture(root, &[&identity, *args].concat()).unwrap();
    }
}

/// Commits files in `root`, changes them, and opens their review. With a
/// `branch` the changes are committed there.
fn review_window(cx: &mut TestAppContext, root: &Path, branch: Option<&str>) -> Headless {
    let lines: Vec<_> = (1..=60).map(|line| format!("line {line}\n")).collect();
    let list = lines.concat();
    let write = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
    write("list.txt", &list);
    write("other.txt", "one\ntwo\n");
    git(
        root,
        &[
            &["init", "-b", "main"],
            &["add", "."],
            &["commit", "-m", "Base"],
        ],
    );
    // One line less, one other line, and a new file.
    write(
        "list.txt",
        &list
            .replace("line 5\n", "")
            .replace("line 40\n", "line forty\n"),
    );
    write("other.txt", "one\n2\n");
    write("added.txt", &lines.concat());
    if let Some(branch) = branch {
        git(
            root,
            &[
                &["switch", "-c", branch],
                &["add", "."],
                &["commit", "-m", "Topic"],
            ],
        );
    }
    open_review(cx, root)
}

/// Opens the review of the repository at `root`.
fn open_review(cx: &mut TestAppContext, root: &Path) -> Headless {
    cx.background_executor.allow_parking();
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
    let mut driver = review_window(cx, &root, None);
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
fn an_edit_in_many_places_is_shown_and_staged_once(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let calls = |name: &str| -> String {
        (1..=3)
            .map(|call| format!("let a{call} = {name}({call});\n{}", "\n".repeat(9)))
            .collect()
    };
    let write = |file: &str, text: &str| fs::write(root.join(file), text).unwrap();
    write("a.txt", &calls("first"));
    write("b.txt", &calls("first"));
    git(
        &root,
        &[
            &["init", "-b", "main"],
            &["add", "."],
            &["commit", "-m", "Base"],
        ],
    );
    write("a.txt", &calls("next"));
    write("b.txt", &format!("{}end\n", calls("next")));
    let mut driver = open_review(cx, &root);
    let mut ui = Ui::new(&mut driver);
    let (a, b) = ("doc.review.a.txt", "doc.review.b.txt");

    // One of the six changes is shown, and what else is new.
    let (first, times) = (format!("{a}.change.1"), format!("{a}.change.1.times"));
    ui.expect_text(&times, "×6").unwrap();
    ui.expect_text("doc.review.place", "1 of 2 changes")
        .unwrap();
    let more = "first → next, 3 more times in 27 lines";
    ui.expect_text(&format!("{b}.hidden.1"), more).unwrap();

    // A click shows those that it stood for.
    ui.click(&format!("{a}.hidden.5")).unwrap();
    ui.expect_text(&times, "×4").unwrap();
    ui.expect_text("doc.review.place", "1 of 4 changes")
        .unwrap();

    // Staging the first one stages those that are still hidden.
    ui.click(&format!("{first}.stage")).unwrap();
    ui.expect_text(&format!("{first}.stage"), "staged").unwrap();
    ui.expect_text(&format!("{a}.change.2.stage"), "not staged")
        .unwrap();
    ui.scroll_at((800., 400.), 100).unwrap();
    ui.expect_text(&format!("{b}.stage"), "partly staged")
        .unwrap();
    let staged = || git_fixture(&root, &["show", ":b.txt"]).unwrap();
    ui.wait_for("the staged changes", |_| staged() == calls("next"))
        .unwrap();
}

#[gpui::test]
fn a_review_shows_and_hides_what_the_user_asks_for(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root, None);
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

#[gpui::test]
fn a_branch_is_reviewed_until_nothing_is_left(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut driver = review_window(cx, &root, Some("topic"));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.review.base", "main").unwrap();
    ui.expect_text("doc.review.summary", "0 of 3 files reviewed, +62 −3")
        .unwrap();
    ui.press("ctrl-alt-g").unwrap();
    let place = format!("file:{}", root.display());
    let listed = |file: &str| {
        let length = place.len();
        format!("view.git.changes.node.review/change:{length}:{place}:file:{file}.check")
    };
    ui.expect_text(&listed("list.txt"), "off").unwrap();

    // One change with a shortcut, which goes on to the next one, and that with
    // a click. The file is out of the way then.
    let added = "doc.review.added.txt";
    ui.click(&format!("{added}.toggle")).unwrap();
    ui.press("ctrl-alt-pagedown").unwrap();
    ui.expect_focused(&id(".source")).unwrap();
    ui.expect_text(&id(".change.1.stage"), "not reviewed")
        .unwrap();
    ui.press("ctrl-alt-a").unwrap();
    ui.expect_text(&id(".change.1.stage"), "reviewed").unwrap();
    ui.expect_text(&id(".stage"), "partly reviewed").unwrap();
    ui.expect_text(&listed("list.txt"), "partly").unwrap();
    ui.expect_text("doc.review.place", "3 of 4 changes")
        .unwrap();
    ui.click(&id(".change.2.stage")).unwrap();
    ui.expect_text(&id(".stage"), "reviewed").unwrap();
    ui.expect_absent(&id(".old")).unwrap();
    ui.expect_text("doc.review.summary", "1 of 3 files reviewed, +62 −3")
        .unwrap();

    // What is left may be in a file that the user collapsed.
    ui.press("ctrl-alt-j").unwrap();
    let other = "doc.review.other.txt";
    ui.expect_focused(&format!("{other}.source")).unwrap();
    ui.press("ctrl-alt-a").unwrap();
    ui.expect_text("doc.review.summary", "2 of 3 files reviewed, +62 −3")
        .unwrap();
    ui.expect_focused(&format!("{added}.source")).unwrap();

    // A later edit is new, and shows alone when the reviewed changes are hidden.
    ui.press("ctrl-alt-pageup").unwrap();
    ui.click(&format!("{other}.toggle")).unwrap();
    ui.click(&format!("{other}.source")).unwrap();
    ui.type_text("new ").unwrap();
    ui.expect_text(&format!("{other}.stage"), "partly reviewed")
        .unwrap();
    ui.click("doc.review.reviewed").unwrap();
    ui.expect_absent(FILE).unwrap();
    ui.expect_text_contains(other, "Modified +1 −1").unwrap();
    ui.expect_text("doc.review.summary", "1 of 3 files reviewed, +61 −1")
        .unwrap();
    ui.press("ctrl-alt-a").unwrap();
    ui.expect_absent(other).unwrap();
    ui.expect_absent(&listed("other.txt")).unwrap();
    ui.click(&listed("added.txt")).unwrap();
    ui.expect_text("doc.review.summary", "3 of 3 files reviewed, +0 −0")
        .unwrap();
    ui.click("doc.review.reviewed").unwrap();
    ui.visible(FILE).unwrap();

    // Any other revision from the dialog, which closes once it was looked up.
    ui.click("doc.review.base").unwrap();
    ui.click("doc.review.base.choose").unwrap();
    ui.expect_focused("view.git.compare.input").unwrap();
    ui.type_text("HEAD").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent("view.git.compare.input").unwrap();
    ui.expect_text_contains("doc.review.base", " Topic")
        .unwrap();
    ui.expect_text("doc.review.summary", "0 of 1 file reviewed, +1 −1")
        .unwrap();
}
