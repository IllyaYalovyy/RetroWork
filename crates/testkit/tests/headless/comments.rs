//! Comments on lines of code: writing, reading, settling and finding them.

use super::*;
use retrowork_platform::test_support::write_script;
use retrowork_testkit::scenarios::git_fixture;

fn id(rest: &str) -> String {
    format!("view.comments.list.{rest}")
}

/// Writes a repository with two sources of some length to `folder`, and
/// opens both. Comments are kept in `folder` too.
fn comments_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    cx.background_executor.allow_parking();
    let root = folder.join("repository");
    fs::create_dir_all(root.join("src")).unwrap();
    git_fixture(&root, &["init"]).unwrap();
    let function = |n: usize| {
        format!(
            "fn step_{n}(input: &Input) -> Output {{\n    let part = input.part({n});\n    part.finish()\n}}\n\n"
        )
    };
    let steps: String = (1..=30).map(function).collect();
    fs::write(root.join("src/steps.rs"), &steps).unwrap();
    fs::write(
        root.join("src/main.rs"),
        format!("fn main() {{}}\n\n{steps}"),
    )
    .unwrap();
    let platform = build_platform(&Options {
        state_dir: Some(folder.join("state")),
        settings: Some(folder.join("settings.toml")),
        ..Options::default()
    });
    let platform = open_test_source(platform, &root.join("src/steps.rs"));
    let platform = open_test_source(platform, &root.join("src/main.rs"));
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(root);
    driver
}

/// Puts the caret on the line `line` of the source in front.
fn go_to_line(ui: &mut Ui<'_>, line: usize) {
    ui.press("ctrl-g").unwrap();
    ui.type_text(&line.to_string()).unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("status.position", &format!("Ln {line}, Col 1"))
        .unwrap();
    ui.expect_focused("doc.source").unwrap();
}

#[gpui::test]
fn a_comment_is_written_and_answered_with_the_keyboard(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut driver = comments_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    ui.click("doc.source").unwrap();
    go_to_line(&mut ui, 4);
    ui.press("ctrl-alt-c").unwrap();
    ui.expect_focused(&id("row.0.text")).unwrap();
    ui.expect_text(&id("add"), "Comment on Line 4").unwrap();
    ui.type_text("Why is `part` not checked?").unwrap();
    ui.press("enter").unwrap();
    ui.type_text("It can be empty.").unwrap();
    ui.press("ctrl-enter").unwrap();

    // The editor has the keyboard again and shows where the comment is.
    let said = "Why is `part` not checked?\nIt can be empty.";
    ui.expect_text(&id("row.0.said.0"), said).unwrap();
    ui.expect_absent(&id("row.0.text")).unwrap();
    ui.expect_focused("doc.source").unwrap();
    ui.expect_text("doc.tints", "4 strong").unwrap();
    ui.expect_selected(&id("row.0"), true).unwrap();
    ui.visible("doc.gutter-action.4").unwrap();

    // The comment moves with its line.
    ui.press("ctrl-home").unwrap();
    ui.type_text("// Start").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text("doc.tints", "5").unwrap();
    ui.expect_selected(&id("row.0"), false).unwrap();
    ui.expect_text(&id("row.0.go"), "Line 5").unwrap();

    // The mark beside the line leads to it, and shows the pane.
    ui.press("ctrl-alt-shift-c").unwrap();
    ui.click("doc.gutter-action.5").unwrap();
    ui.expect_text("status.position", "Ln 5, Col 1").unwrap();
    ui.expect_selected(&id("row.0"), true).unwrap();
    ui.press("ctrl-home").unwrap();

    // The next comment is a key away, and the first key replies there.
    ui.expect_text(&id("add"), "Comment on Line 1").unwrap();
    ui.press("alt-f9").unwrap();
    ui.expect_text("status.position", "Ln 5, Col 1").unwrap();
    ui.expect_text(&id("add"), "Reply on Line 5").unwrap();
    ui.press("ctrl-alt-c").unwrap();
    ui.expect_focused(&id("row.0.text")).unwrap();
    ui.type_text("Never mind").unwrap();
    // Escape leaves the text for later. The key returns to it.
    ui.press("escape").unwrap();
    ui.expect_focused("doc.source").unwrap();
    ui.press("ctrl-alt-c").unwrap();
    ui.expect_focused(&id("row.0.text")).unwrap();
    ui.expect_text(&id("row.0.text"), "Never mind").unwrap();
    ui.press("ctrl-enter").unwrap();
    ui.expect_text(&id("row.0.said.1"), "Never mind").unwrap();
    // An empty field goes away with Escape.
    ui.press("ctrl-alt-c").unwrap();
    ui.visible(&id("row.0.text")).unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent(&id("row.0.text")).unwrap();
    // Another key settles the matter.
    ui.press("ctrl-alt-enter").unwrap();
    ui.expect_text(&id("empty"), "There are no comments in this file.")
        .unwrap();
    ui.expect_text("doc.tints", "").unwrap();
}

#[gpui::test]
fn a_long_comment_shows_its_beginning_and_the_field_in_use(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut driver = comments_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    ui.click("doc.source").unwrap();
    // The second one is taller than the pane.
    for (row, line, lines) in [(0, 4, 1), (1, 60, 45)] {
        go_to_line(&mut ui, line);
        ui.press("ctrl-alt-c").unwrap();
        ui.expect_focused(&id(&format!("row.{row}.text"))).unwrap();
        for _ in 0..lines {
            ui.type_text("a").unwrap();
            ui.press("enter").unwrap();
        }
        ui.press("ctrl-enter").unwrap();
        ui.expect_focused("doc.source").unwrap();
    }

    ui.press("alt-f9").unwrap();
    ui.expect_selected(&id("row.0"), true).unwrap();
    ui.visible(&id("row.0.go")).unwrap();
    ui.press("alt-f9").unwrap();
    ui.expect_selected(&id("row.1"), true).unwrap();
    ui.visible(&id("row.1.go")).unwrap();
    // The reply is written below all of the text.
    ui.press("ctrl-alt-c").unwrap();
    ui.expect_focused(&id("row.1.text")).unwrap();
    ui.type_text("Yes").unwrap();
    ui.visible(&id("row.1.submit")).unwrap();
}

#[gpui::test]
fn comments_are_managed_with_the_pointer(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut driver = comments_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    ui.click("doc.source").unwrap();
    go_to_line(&mut ui, 3);
    ui.press_repeatedly("shift-down", 4).unwrap();
    ui.press("ctrl-alt-c").unwrap();
    // The whole selected lines, without the one that the selection ends before.
    ui.expect_text(&id("row.0.go"), "Lines 3–6").unwrap();
    ui.expect_text(&id("row.0.submit"), "Comment").unwrap();
    ui.type_text("A first step").unwrap();
    ui.click(&id("row.0.submit")).unwrap();
    ui.expect_text("doc.tints", "3-6").unwrap();

    ui.click(&id("row.0.reply")).unwrap();
    ui.expect_focused(&id("row.0.text")).unwrap();
    ui.type_text("Discarded").unwrap();
    ui.click(&id("row.0.discard")).unwrap();
    ui.expect_absent(&id("row.0.text")).unwrap();
    ui.click(&id("row.0.said.0.edit")).unwrap();
    ui.expect_text(&id("row.0.text"), "A first step").unwrap();
    ui.press("ctrl-end").unwrap();
    ui.type_text(", then others").unwrap();
    ui.click(&id("row.0.submit")).unwrap();
    ui.expect_text(&id("row.0.said.0"), "A first step, then others")
        .unwrap();

    // A second comment, on a line further down.
    go_to_line(&mut ui, 60);
    ui.click(&id("add")).unwrap();
    ui.expect_focused(&id("row.1.text")).unwrap();
    ui.type_text("Far away").unwrap();
    ui.press("ctrl-enter").unwrap();
    ui.click(&id("row.0.go")).unwrap();
    ui.expect_text("status.position", "Ln 3, Col 1").unwrap();
    ui.expect_focused("doc.source").unwrap();

    // A resolved comment leaves the list and the text, and can be listed.
    ui.click(&id("row.0.resolve")).unwrap();
    ui.expect_text("doc.tints", "60").unwrap();
    ui.expect_text(&id("row.0.said.0"), "Far away").unwrap();
    ui.expect_text(&id("resolved"), "Resolved (1)").unwrap();
    ui.click(&id("resolved")).unwrap();
    ui.visible(&id("row.0.tag.resolved")).unwrap();
    ui.click(&id("row.0.said.0.delete")).unwrap();
    ui.click("dialog.delete-comment.confirm").unwrap();
    ui.expect_text(&id("row.0.said.0"), "Far away").unwrap();
    ui.expect_absent(&id("row.1")).unwrap();
}

/// Has `script` answer in the place of Claude, as the settings in `folder` say.
fn answer_with(folder: &Path, script: &str) {
    let program = folder.join("claude");
    write_script(&program, script);
    let settings = format!("[assistant]\nprovider = \"claude\"\nprogram = {program:?}\n");
    fs::write(folder.join("settings.toml"), settings).unwrap();
}

/// The assistant answers beside the code while the user goes on in the editor.
#[gpui::test]
fn a_question_in_a_comment_is_answered_there(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let go = folder.path().join("go");
    let answer =
        r#"{"type":"result","structured_output":{"answer":"No, see [it](src/steps.rs:3)."}}"#;
    answer_with(
        folder.path(),
        &format!("read -r question\nuntil [ -e {go:?} ]; do sleep 0.05; done\necho '{answer}'\n"),
    );
    let mut driver = comments_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    ui.click("doc.source").unwrap();
    go_to_line(&mut ui, 4);
    ui.press("ctrl-alt-c").unwrap();
    ui.type_text("Can `part` be empty?").unwrap();
    ui.press("ctrl-shift-enter").unwrap();
    ui.expect_text(&id("row.0.said.0"), "Can `part` be empty?")
        .unwrap();
    ui.expect_text(&id("row.0.asked"), "Claude (sonnet) reads the code…")
        .unwrap();
    // Meanwhile the editor has the keyboard, and keeps it when the answer comes.
    ui.expect_focused("doc.source").unwrap();
    ui.type_text("// ").unwrap();
    fs::write(&go, "").unwrap();
    let answer = "No, see [it](src/steps.rs:3).";
    ui.expect_text(&id("row.0.said.1"), answer).unwrap();
    ui.expect_absent(&id("row.0.asked")).unwrap();
    ui.expect_focused("doc.source").unwrap();
    ui.expect_absent(&id("row.0.ask")).unwrap();

    // The buttons ask too: for a new reply, and for one that was only saved.
    ui.click(&id("row.0.reply")).unwrap();
    ui.type_text("Are you sure?").unwrap();
    ui.click(&id("row.0.submit-ask")).unwrap();
    ui.expect_text(&id("row.0.said.3"), answer).unwrap();
    ui.press("ctrl-alt-c").unwrap();
    ui.type_text("Really?").unwrap();
    ui.press("ctrl-enter").unwrap();
    fs::remove_file(&go).unwrap();
    ui.click(&id("row.0.ask")).unwrap();
    ui.click(&id("row.0.asked.stop")).unwrap();
    ui.expect_absent(&id("row.0.asked")).unwrap();
    ui.visible(&id("row.0.ask")).unwrap();
}

#[gpui::test]
fn comments_on_other_files_are_a_click_away(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut driver = comments_window(cx, folder.path());
    let steps = driver.files.clone().unwrap().join("src/steps.rs");
    let steps = format!("doc.tab.projects.source:{}", steps.display());
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    ui.click("doc.source").unwrap();
    go_to_line(&mut ui, 100);
    ui.press("ctrl-alt-c").unwrap();
    ui.type_text("In main").unwrap();
    ui.press("ctrl-enter").unwrap();
    ui.expect_text(&id("row.0.said.0"), "In main").unwrap();
    ui.click(&steps).unwrap();
    ui.expect_text(&id("empty"), "There are no comments in this file.")
        .unwrap();
    ui.click(&id("scope.all")).unwrap();
    ui.expect_text(&id("row.0"), "1").unwrap();
    ui.expect_text(&id("row.1.said.0"), "In main").unwrap();
    ui.click(&id("row.1.go")).unwrap();
    ui.expect_text("status.position", "Ln 100, Col 1").unwrap();
    ui.expect_text("doc.tints", "100 strong").unwrap();
    ui.expect_selected(&id("row.1"), true).unwrap();
}
