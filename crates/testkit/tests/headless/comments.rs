//! Comments on lines of code: writing, reading, settling and finding them.

use super::*;
use retrowork_platform::DocumentKind;
use retrowork_testkit::scenarios::git_fixture;

fn id(rest: &str) -> String {
    format!("view.comments.list.{rest}")
}

/// Writes a repository with two sources of some length to `folder`, and
/// opens both. Comments are kept in `folder` too.
fn comments_window(cx: &mut TestAppContext, folder: &Path) -> Headless {
    let platform = comments_platform(folder);
    let root = folder.join("repository");
    let platform = open_test_source(platform, &root.join("src/steps.rs"));
    let platform = open_test_source(platform, &root.join("src/main.rs"));
    let mut driver = Headless::launch(cx, platform);
    driver.files = Some(root);
    driver
}

/// The application with that repository, in which nothing is open yet.
fn comments_platform(folder: &Path) -> Platform {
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
    build_platform(&Options {
        state_dir: Some(folder.join("state")),
        settings: Some(folder.join("settings.toml")),
        ..Options::default()
    })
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

    // The icon in the status bar leads to what was asked, and its menu stops it.
    const ICON: &str = "status.assistant";
    ui.expect_tooltip(ICON, "The assistant is idle").unwrap();
    ui.expect_absent("status.assistant.spinner").unwrap();
    ui.click(&id("row.0.ask")).unwrap();
    ui.visible("status.assistant.spinner").unwrap();
    ui.expect_tooltip(ICON, "Answer to a comment: Claude (sonnet)")
        .unwrap();
    ui.click(ICON).unwrap();
    ui.expect_text("view.output.action.output.source", "Assistant")
        .unwrap();
    ui.expect_focused("view.assistant.requests.lines").unwrap();
    ui.press("ctrl-f").unwrap();
    ui.type_text("Really?").unwrap();
    ui.expect_text("view.assistant.requests.find.count", "1/2")
        .unwrap();
    ui.press("escape").unwrap();
    ui.expect_text("view.assistant.requests.lines", "Really?")
        .unwrap();
    ui.right_click(ICON).unwrap();
    ui.click("menu.assistant.menu.stop").unwrap();
    ui.expect_absent("status.assistant.spinner").unwrap();
    ui.expect_absent(&id("row.0.asked")).unwrap();
    ui.visible(&id("row.0.ask")).unwrap();

    // The menu opens the settings with those of the assistant.
    ui.right_click(ICON).unwrap();
    ui.click("menu.assistant.menu.settings").unwrap();
    ui.visible("doc.field.assistant.provider").unwrap();
}

/// A failure is marked until its error was on the screen, wherever the list of requests
/// was scrolled to and whatever was asked since.
#[gpui::test]
fn the_icon_leads_to_a_failure_that_was_not_seen(cx: &mut TestAppContext) {
    const ICON: &str = "status.assistant";
    const FAILED: &str = "Failed: Answer to a comment, Claude (sonnet): Log in first";
    const ERROR: &str = "Log in first";
    let folder = tempfile::tempdir().unwrap();
    let go = folder.path().join("go");
    answer_with(
        folder.path(),
        &format!(
            "read -r question\ncase \"$question\" in *Second*) sleep 60;; esac\n\
             until [ -e {go:?} ]; do sleep 0.05; done\necho '{ERROR}' >&2\nexit 1\n"
        ),
    );
    let mut driver = comments_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    ui.click("doc.source").unwrap();
    for (row, line, question) in [(0, 4, "First?"), (1, 60, "Second?")] {
        go_to_line(&mut ui, line);
        ui.press("ctrl-alt-c").unwrap();
        ui.type_text(question).unwrap();
        ui.press("ctrl-shift-enter").unwrap();
        ui.visible(&id(&format!("row.{row}.asked"))).unwrap();
    }
    // The user reads the beginning of the list when the first one fails.
    ui.click(ICON).unwrap();
    ui.expect_focused("view.assistant.requests.lines").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.visible("view.assistant.requests.line.0").unwrap();
    fs::write(&go, "").unwrap();
    ui.visible(&id("row.0.asked.again")).unwrap();
    ui.expect_tooltip(ICON, FAILED).unwrap();
    ui.visible("view.assistant.requests.line.0").unwrap();

    // It also stays while Output shows something else.
    ui.click("view.output.action.output.source").unwrap();
    ui.click("view.output.action.output.source.output.messages")
        .unwrap();
    ui.expect_tooltip(ICON, FAILED).unwrap();
    ui.click(ICON).unwrap();
    ui.expect_focused("view.assistant.requests.lines").unwrap();
    ui.press("shift-end").unwrap();
    ui.expect_text("view.assistant.requests.lines", ERROR)
        .unwrap();
    ui.expect_tooltip(ICON, "Answer to a comment: Claude (sonnet)\nClick")
        .unwrap();
}

/// What the assistant says about changes becomes comments, which lead to the
/// lines in the review.
#[gpui::test]
fn the_assistant_comments_on_the_changes_in_the_review(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let remark = |file: &str, line: usize, text: &str| serde_json::json!({ "file": file, "first_line": line, "last_line": line, "text": text });
    let remarks = [
        remark("src/main.rs", 4, "`part` can be empty."),
        remark("./src/steps.rs", 148, "This one never ends."),
        remark("tests/steps.rs", 7, "This test is missing."),
        remark("../secret", 1, "Not in the project."),
    ];
    let answer = serde_json::json!({
        "type": "result",
        "structured_output": { "remarks": remarks },
        "total_cost_usd": 0.05,
    });
    let [question, go] = ["question", "go"].map(|file| folder.path().join(file));
    answer_with(
        folder.path(),
        &format!(
            "read -r question\necho \"$question\" > {question:?}\n\
             until [ -e {go:?} ]; do sleep 0.05; done\necho '{answer}'\n"
        ),
    );
    let platform = comments_platform(folder.path());
    let elsewhere = folder.path().join("elsewhere/other.rs");
    fs::create_dir(elsewhere.parent().unwrap()).unwrap();
    fs::write(&elsewhere, "fn other() {}\n").unwrap();
    let mut platform = open_test_source(platform, &elsewhere);
    let root = folder.path().join("repository").canonicalize().unwrap();
    fs::write(root.join(".env"), "KEY=1\n").unwrap();
    let review = DocumentKind::literal("git.review");
    (platform.shell_mut()).open_document(review, root.to_string_lossy());
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch_sized(cx, platform, (1600, 900));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text("doc.review.summary", "3 files, +303 −0")
        .unwrap();
    // What is typed there counts before it is saved.
    ui.click("doc.review.src/main.rs.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("end").unwrap();
    ui.type_text(" // Not saved").unwrap();
    ui.press("ctrl-alt-shift-c").unwrap();
    ui.expect_text(&id("review"), "Review with Claude…")
        .unwrap();
    // The menu of the review, which Git brings, offers the same.
    ui.click("menu.git").unwrap();
    ui.point_at("menu.review").unwrap();
    let item = "menu.review.review-with-assistant";
    ui.expect_text(item, "Have Assistant Review Changes…")
        .unwrap();
    ui.press("escape").unwrap();
    ui.click(&id("review")).unwrap();
    let changes = "of the review in front 3 files";
    ui.expect_text(&reviewed(0), changes).unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains(&id("review"), "reads the changes")
        .unwrap();
    // The remarks stay with the changes, wherever the user is meanwhile.
    ui.click(&format!("doc.tab.projects.source:{}", elsewhere.display()))
        .unwrap();
    ui.expect_text_contains("doc.source", "fn other()").unwrap();
    fs::write(&go, "").unwrap();
    ui.expect_text(
        "status.message",
        "Claude (sonnet) has 3 remarks on the changes. The output has 1 remark on files outside of \
         the project. It read 2 files with 302 lines for mistakes, concurrency, performance, \
         names, structure and idiom. Left out: 1 file that the assistant may not see. That is \
         worth $0.050",
    )
    .unwrap();
    ui.expect_absent(&id("row.0")).unwrap();
    ui.click(&format!("doc.tab.git.review:{}", root.display()))
        .unwrap();
    ui.expect_text(&id("row.0"), "1").unwrap();
    ui.expect_text(&id("row.1.said.0"), "`part` can be empty.")
        .unwrap();
    ui.expect_text(&id("row.3.said.0"), "This one never ends.")
        .unwrap();
    ui.click(&id("row.3.go")).unwrap();
    ui.expect_text("status.position", "Ln 148, Col 1").unwrap();
    ui.visible("doc.review.src/steps.rs").unwrap();
    // The header of the file tells that it has a comment, and leads there.
    let count = "doc.review.src/steps.rs.comments";
    ui.expect_text(count, "1 comment").unwrap();
    ui.expect_absent("doc.review..env.comments").unwrap();
    ui.click("doc.review.src/steps.rs.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.expect_text("status.position", "Ln 1, Col 1").unwrap();
    ui.click(count).unwrap();
    ui.expect_text("status.position", "Ln 148, Col 1").unwrap();
    let asked = fs::read_to_string(question).unwrap();
    for part in [
        "## src/main.rs: Added",
        "on disk it is older",
        "fn main() {} // Not saved",
    ] {
        assert!(asked.contains(part), "{part:?} in {asked}");
    }
    assert!(!asked.contains("KEY=1"), "{asked}");
}

/// A row of the dialog in which the user chooses what is reviewed.
fn reviewed(row: usize) -> String {
    format!("view.comments.review-code.row.{row}")
}

/// The user chooses code for a review: a folder in one tree, the project in the
/// other, then selected lines in the editor. They also choose what it looks for.
/// Remarks on critical mistakes come first.
#[gpui::test]
fn the_assistant_reviews_code_that_the_user_chooses(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let remark = |file: &str, line: usize, text: &str, critical: bool| serde_json::json!({ "file": file, "first_line": line, "last_line": line, "topic": "mistake", "text": text, "critical": critical });
    let remarks = [
        remark("src/main.rs", 4, "`part` can be empty.", false),
        remark("src/steps.rs", 148, "This one never ends.", true),
    ];
    let answer = serde_json::json!({
        "type": "result",
        "structured_output": { "remarks": remarks },
        "total_cost_usd": 0.05,
    });
    let [asked, go] = ["asked", "go"].map(|file| folder.path().join(file));
    answer_with(
        folder.path(),
        &format!(
            "printf '%s\\n' \"$@\" > {asked:?}\nread -r question\n\
             until [ -e {go:?} ]; do sleep 0.05; done\necho '{answer}'\n"
        ),
    );
    let mut platform = comments_platform(folder.path());
    let root = folder.path().join("repository").canonicalize().unwrap();
    let test = root.join("tests/all.rs");
    fs::create_dir(root.join("tests")).unwrap();
    fs::write(&test, "fn all() {}\n").unwrap();
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let args = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&args)).unwrap();
    let platform = open_test_source(platform, &test);
    let mut driver = Headless::launch_sized(cx, platform, (1600, 900));
    let mut ui = Ui::new(&mut driver);
    let entry = reviewed;
    let field = |name: &str| format!("view.comments.review-code.field.{name}");
    ui.click("dock.left.tab.projects.files").unwrap();
    ui.right_click(&row("src")).unwrap();
    ui.click("context.tree.projects.files.review-code").unwrap();
    let src = "2 files, about $0.07";
    ui.expect_text(&entry(0), src).unwrap();
    ui.expect_text_contains(&entry(1), "the whole project 3 files")
        .unwrap();
    ui.type_text("all").unwrap();
    ui.expect_text_contains(&entry(0), "tests about").unwrap();
    ui.press_repeatedly("backspace", 3).unwrap();
    ui.expect_text(&entry(0), src).unwrap();
    // All topics but the last are on. Enter also starts the review from the text.
    for (topic, state) in [(0, "on"), (3, "on"), (5, "on"), (6, "off")] {
        ui.expect_text(&field(&format!("topics.{topic}")), state)
            .unwrap();
    }
    ui.click(&field("topics.3")).unwrap();
    ui.expect_text(&field("topics.3"), "off").unwrap();
    ui.click(&field("wish")).unwrap();
    ui.type_text("magic numbers").unwrap();
    ui.press("enter").unwrap();
    ui.expect_absent(&entry(0)).unwrap();
    ui.expect_text_contains(&id("review"), "reads the code")
        .unwrap();
    fs::write(&go, "").unwrap();
    let result = "Claude (sonnet) has 2 remarks on src/. It read 2 files with 302 lines for \
                  mistakes, concurrency, performance, structure, idiom and “magic numbers”. That \
                  is worth $0.050";
    ui.expect_text(&id("report"), result).unwrap();
    ui.expect_absent(&id("report.again")).unwrap();
    let instructions = fs::read_to_string(&asked).unwrap();
    assert!(instructions.contains("- idiom:") && !instructions.contains("- naming:"));
    ui.expect_text("status.message", result).unwrap();
    ui.click(&id("report.dismiss")).unwrap();
    ui.expect_absent(&id("report")).unwrap();
    ui.expect_text(&id("row.1.said.0"), "This one never ends.")
        .unwrap();
    ui.visible(&id("row.1.tag.critical")).unwrap();
    ui.visible(&id("row.1.tag.mistake")).unwrap();
    ui.expect_text(&id("row.3.said.0"), "`part` can be empty.")
        .unwrap();
    ui.expect_absent(&id("row.3.tag.critical")).unwrap();
    ui.click(&id("row.1.go")).unwrap();
    ui.expect_text("status.position", "Ln 148, Col 1").unwrap();
    ui.expect_text("doc.tints", "148 strong").unwrap();

    // The whole project, from the other tree. What was remarked before is kept back,
    // until a click asks for all of it.
    ui.click("dock.left.tab.projects.tree").unwrap();
    ui.right_click("view.projects.tree.node.p1/project")
        .unwrap();
    ui.click("context.tree.projects.tree.review-code").unwrap();
    ui.expect_text(&entry(0), "the whole project 3 files, about $0.07")
        .unwrap();
    ui.expect_text(&field("topics.3"), "off").unwrap();
    ui.expect_text(&field("wish"), "magic numbers").unwrap();
    ui.press("enter").unwrap();
    let beside = "2 new remarks on the project beside 2 earlier remarks. It read 3 files";
    ui.expect_text_contains(&id("report"), beside).unwrap();
    ui.click(&id("report.again")).unwrap();
    ui.expect_text_contains(&id("report"), "has 2 remarks on the project. It")
        .unwrap();
    ui.expect_absent(&id("report.again")).unwrap();
    ui.click(&id("row.1.go")).unwrap();
    ui.expect_focused("doc.source").unwrap();

    fs::remove_file(&go).unwrap();
    ui.expect_text(&id("review"), "Review with Claude…")
        .unwrap();
    ui.click(&id("review")).unwrap();
    ui.expect_text_contains(&entry(0), "src about").unwrap();
    ui.expect_text(&entry(1), src).unwrap();
    ui.press("escape").unwrap();
    ui.expect_absent(&entry(0)).unwrap();
    ui.press_repeatedly("shift-down", 2).unwrap();
    ui.press("shift-f10").unwrap();
    ui.click("context.editor.review-code").unwrap();
    ui.expect_text(&entry(0), "src/steps.rs about $0.06")
        .unwrap();
    ui.click(&entry(0)).unwrap();
    ui.expect_text_contains(&id("review"), "reads the code")
        .unwrap();
    ui.click(&id("review.stop")).unwrap();
    ui.expect_text(&id("review"), "Review with Claude…")
        .unwrap();
}

/// The user chooses in the header of Comments how far down the list the assistant
/// comments by itself. A comment comes while they type on, which it does not disturb.
#[gpui::test]
fn a_comment_that_comes_by_itself_leaves_the_text_and_the_keyboard_alone(cx: &mut TestAppContext) {
    // Nothing is told of files in a folder whose name starts with a dot.
    let folder = tempfile::Builder::new().prefix("code").tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let answer = |output: serde_json::Value| serde_json::json!({ "type": "result", "structured_output": output, "total_cost_usd": 0.02 });
    let remark = |line: &str, topic: &str, text: &str| serde_json::json!({ "line": line, "topic": topic, "remark": text, "critical": false });
    let remarks = answer(serde_json::json!({ "remarks": [
        remark("let mut sum = 0;", "idiom", "An iterator can add these."),
        remark("for price in prices {", "naming", "`price` is a poor name."),
    ] }));
    let confirmed = answer(serde_json::json!({ "confirmed": [
        { "number": 1, "remark": "`prices.iter().sum()` says the same.", "critical": false },
    ] }));
    // The second model answers when the test wants it to.
    let go = folder.join("go");
    let script = format!(
        "read -r question\ncase \"$question\" in\n*'The remarks:'*)\n\
         touch {asked:?}\nwhile [ ! -e {go:?} ]; do sleep 0.02; done\necho '{confirmed}' ;;\n\
         *) echo '{remarks}' ;;\nesac\n",
        asked = folder.join("asked"),
    );
    answer_with(&folder, &script);
    let root = folder.join("repository");
    fs::create_dir_all(root.join("src")).unwrap();
    git_fixture(&root, &["init"]).unwrap();
    let manifest =
        "[package]\nname = \"prices\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n";
    fs::write(root.join("Cargo.toml"), manifest).unwrap();
    let source = root.join("src/lib.rs");
    let text = "//! Prices.\n\n/// Adds.\n#[must_use]\npub fn total(prices: &[u32]) -> u32 {\n    \
                let mut sum = 0;\n    for price in prices {\n        sum += price;\n    }\n    \
                sum\n}\n\n// \n";
    fs::write(&source, text).unwrap();
    let mut platform = build_platform(&Options {
        state_dir: Some(folder.join("state")),
        settings: Some(folder.join("settings.toml")),
        ..Options::default()
    });
    let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    let directory = serde_json::json!({ "directory": root });
    platform.execute(&open, Some(&directory)).unwrap();
    let platform = open_test_source(platform, &source);
    let mut driver = Headless::launch_sized(cx, platform, (1400, 900));
    let mut ui = Ui::new(&mut driver);
    let slowly = Duration::from_secs(40);

    const LEVEL: &str = "view.comments.list.action.comments.unasked";
    ui.press("ctrl-alt-shift-c").unwrap();
    ui.expect_text(LEVEL, "Unasked comments: off").unwrap();
    ui.click(LEVEL).unwrap();
    ui.click(&format!("{LEVEL}.idiom")).unwrap();
    ui.expect_text(LEVEL, "Unasked comments: up to idiom")
        .unwrap();
    // Clippy runs the code of the project, which the user has to allow.
    ui.allowing(slowly, |ui| {
        ui.expect_text_contains(&id("notice"), "would run code of prices")
    })
    .unwrap();
    ui.click(scenarios::PROJECTS_TAB).unwrap();
    ui.click("view.projects.tree.button.allow-code").unwrap();
    ui.allowing(slowly, |ui| ui.expect_absent(&id("notice")))
        .unwrap();
    ui.click("dock.right.hide").unwrap();
    ui.expect_absent("dock.right").unwrap();

    ui.click("doc.source").unwrap();
    go_to_line(&mut ui, 8);
    ui.press("end").unwrap();
    ui.press("backspace").unwrap();
    ui.type_text(" + 1;").unwrap();
    ui.press("ctrl-s").unwrap();
    go_to_line(&mut ui, 13);
    ui.press("end").unwrap();
    let asked = folder.join("asked");
    ui.allowing(slowly, |ui| {
        ui.wait_for("the second model to be asked", |_| asked.exists())
            .map(drop)
    })
    .unwrap();
    // The user writes until the comment is there, and then on.
    let mut written = "// ".to_owned();
    fs::write(&go, "").unwrap();
    let mut is_there = false;
    while !is_there {
        assert!(written.len() < 3000, "no comment came");
        ui.type_text("word ").unwrap();
        written.push_str("word ");
        let shown = ui.wait_for("the window", |_| true).unwrap();
        is_there = shown.text("doc.tints") == Some("6");
    }
    ui.type_text("end").unwrap();
    written.push_str("end");
    ui.expect_focused("doc.source").unwrap();
    ui.expect_text_contains("doc.source", &written).unwrap();
    let position = format!("Ln 13, Col {}", written.len() + 1);
    ui.expect_text("status.position", &position).unwrap();
    ui.expect_absent("dock.right").unwrap();
    ui.expect_tooltip("status.assistant", "1 unread comment in Comments")
        .unwrap();

    // Its mark leads to it. Then it is read.
    ui.click("doc.gutter-action.6").unwrap();
    ui.expect_text(&id("row.0.said.0"), "`prices.iter().sum()` says the same.")
        .unwrap();
    ui.visible(&id("row.0.tag.idiom")).unwrap();
    ui.expect_absent(&id("row.1")).unwrap();
    ui.click(&id("row.0.said.0.dismiss")).unwrap();
    ui.expect_absent(&id("row.0")).unwrap();
    ui.expect_text("doc.tints", "").unwrap();
}

/// A comment that another program makes above the first one is seen, as long as
/// the user has not scrolled down.
#[gpui::test]
fn what_comes_first_is_seen_at_the_top(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let mut driver = comments_window(cx, folder.path());
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("doc.source", "fn main()").unwrap();
    ui.click("doc.source").unwrap();
    go_to_line(&mut ui, 9);
    ui.press("ctrl-alt-c").unwrap();
    ui.type_text("Mine").unwrap();
    ui.press("ctrl-enter").unwrap();
    ui.expect_text(&id("row.0.said.0"), "Mine").unwrap();
    let kept = fs::read_dir(folder.path().join("state/comments")).unwrap();
    let kept = kept.map(|entry| entry.unwrap().path()).next().unwrap();
    let comment = |n: usize| {
        let comment = serde_json::json!({
            "schema": 1,
            "path": "src/main.rs",
            "lines": { "line": 5 * n - 1, "code": [format!("    let part = input.part({n});")] },
            "entries": [{
                "author": { "assistant": "Claude" },
                "written": "2026-01-02T03:04:05Z",
                "text": format!("On step {n}"),
            }],
        });
        fs::write(kept.join(format!("{n}.json")), comment.to_string()).unwrap();
    };
    (3..=20).for_each(comment);
    ui.expect_text(&id("row.1.said.0"), "On step 3").unwrap();
    comment(1);
    ui.expect_text(&id("row.0.said.0"), "On step 1").unwrap();
    ui.visible(&id("row.0")).unwrap();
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
