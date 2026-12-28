//! The Comments module through the platform's public API, with real files, a
//! real repository and a real folder that keeps the comments.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use retrowork_assistant::{Assistant, AssistantModule};
use retrowork_comments::{
    COMMAND_ADD, COMMAND_ASK, COMMAND_COPY, COMMAND_NEXT, COMMAND_PREVIOUS, COMMAND_RESOLVE,
    COMMAND_REVIEW_CODE, COMMAND_SHOW, CommentsModule, ThreadId, VIEW_COMMENTS, VIEW_REVIEW,
    pane::{Asked, Card, Code, PaneEvent, PaneModel, Reviewed, Scope},
};
use retrowork_editor::{COMMAND_SAVE, DOCUMENT_SOURCE, EditorModule};
use retrowork_platform::{
    ChooserModel, CommandError, CommandId, DesktopRequest, DocumentId, DocumentKind, FileCount,
    FocusTarget, GutterShape, NativeValue, Platform, TextPoint, Tone, ViewContent, ViewEvent,
    ViewId, ViewLocation, ViewTarget,
    document_session::{DocumentSession, LineTint, SourceEvent},
    test_support::write_script,
};
use retrowork_projects::ProjectsModule;

const TEXT: &str = "\
fn first() {
    let answer = compute_the_answer();
    report(answer);
}

fn second() {
    let question = remember_the_question();
    repeat(question);
}
";

/// A repository with two sources, and a folder for the state beside it.
struct Fixture {
    _folder: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let fixture = Self {
            state: root.join("state"),
            root: root.join("repository"),
            _folder: folder,
        };
        fs::create_dir_all(fixture.root.join("src")).unwrap();
        fs::create_dir(&fixture.state).unwrap();
        let output = Command::new("git")
            .arg("init")
            .current_dir(&fixture.root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        fs::write(fixture.main(), TEXT).unwrap();
        fs::write(fixture.other(), "// Other\nfn third_function() {}\n").unwrap();
        fixture
    }

    fn settings(&self) -> PathBuf {
        self.state.join("settings.toml")
    }

    /// Has `script` answer in the place of Claude. It runs in the folder of
    /// the state.
    fn answer_with(&self, script: &str) {
        let program = self.state.join("claude");
        let start = format!("pwd > {0:?}/place\ncd {0:?}\n{script}", self.state);
        write_script(&program, &start);
        self.open_to_claude(&[]);
    }

    /// Lets Claude see these hidden files.
    fn open_to_claude(&self, hidden: &[&str]) {
        let program = self.state.join("claude");
        let settings = format!(
            "[assistant]\nprovider = \"claude\"\nclaude-program = {program:?}\nhidden-files = {hidden:?}\n"
        );
        fs::write(self.settings(), settings).unwrap();
    }

    fn main(&self) -> PathBuf {
        self.root.join("src/main.rs")
    }

    fn other(&self) -> PathBuf {
        self.root.join("src/other.rs")
    }

    fn platform(&self) -> Platform {
        let platform = Platform::builder()
            .user_settings(self.settings())
            .module(AssistantModule)
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(CommentsModule::with_folder(Some(
                self.state.join("comments"),
            )))
            .state_file(self.state.join("state.json"))
            .build();
        assert!(platform.modules().iter().all(|module| module.is_active()));
        platform
    }

    /// The files of the threads, with their contents.
    fn threads(&self) -> Vec<(PathBuf, serde_json::Value)> {
        let Ok(homes) = fs::read_dir(self.state.join("comments")) else {
            return Vec::new();
        };
        (homes.flat_map(|home| fs::read_dir(home.unwrap().path()).unwrap()))
            .map(|file| file.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ending| ending == "json"))
            .filter_map(|path| {
                let text = fs::read_to_string(&path).ok()?;
                Some((path, serde_json::from_str(&text).ok()?))
            })
            .collect()
    }
}

/// Runs inbox completions until `condition` holds.
fn settle(platform: &mut Platform, what: &str, condition: impl Fn(&Platform) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition(platform) {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        platform.wait(Duration::from_millis(20));
        platform.pump();
    }
}

fn open(platform: &mut Platform, path: &Path) -> DocumentId {
    platform.shell_mut().open_document(
        DocumentKind::literal(DOCUMENT_SOURCE),
        path.to_str().unwrap(),
    );
    platform.flush_requests().unwrap();
    let id = platform.shell().active_document().unwrap().id;
    settle(platform, "the comments of the file are known", |platform| {
        pane(platform).target.is_ok()
    });
    id
}

fn session(platform: &Platform, id: DocumentId) -> DocumentSession {
    let Some(ViewContent::Source(model)) = platform.document_content(id) else {
        panic!("a source")
    };
    model.editing.expect("an editable source")
}

/// Edits a document as its editor does.
fn edit(platform: &mut Platform, id: DocumentId, change: impl Fn(&str) -> String) {
    let mut text = session(platform, id).text();
    let changed = change(&text.to_string());
    text.remove(0..text.len());
    text.insert(0, &changed);
    let event = SourceEvent::Edited(text).into();
    platform
        .view_event(&ViewTarget::Document(id), event)
        .unwrap();
}

fn save(platform: &mut Platform, id: DocumentId) {
    execute(platform, COMMAND_SAVE).unwrap();
    settle(platform, "the file is saved", |platform| {
        !session(platform, id).status().dirty
    });
}

/// Where a jump asked the editor to put the caret, which it then does.
fn jumped(platform: &Platform) -> Option<TextPoint> {
    let document = platform.shell().active_document()?;
    let Some(ViewContent::Source(model)) = platform.document_content(document.id) else {
        return None;
    };
    let point = model.reveal?.point;
    document.provider.analysis_session()?.set_cursor(point);
    Some(point)
}

fn execute(platform: &mut Platform, id: &str) -> Result<(), CommandError> {
    platform.execute(&CommandId::new(id).unwrap(), None)
}

fn pane(platform: &Platform) -> PaneModel {
    let view = ViewId::literal(VIEW_COMMENTS);
    let Some(ViewContent::Native(model)) = platform.view_content(&view) else {
        panic!("a native view")
    };
    model.get::<PaneModel>().unwrap().clone()
}

fn cards(platform: &Platform) -> Vec<Card> {
    (pane(platform).files.iter())
        .flat_map(|file| file.cards.clone())
        .collect()
}

/// The rows, the state of the code and the texts of the listed comments.
fn listed(platform: &Platform) -> Vec<(std::ops::Range<usize>, Code, Vec<String>)> {
    (cards(platform).into_iter())
        .map(|card| {
            let texts = card.entries.into_iter().map(|said| said.text).collect();
            (card.rows, card.state, texts)
        })
        .collect()
}

fn try_send(platform: &mut Platform, event: PaneEvent) -> Result<(), CommandError> {
    let pane = ViewTarget::View(ViewId::literal(VIEW_COMMENTS));
    platform.view_event(&pane, ViewEvent::Native(NativeValue::new(event)))
}

fn send(platform: &mut Platform, event: PaneEvent) {
    try_send(platform, event).unwrap();
}

/// The comment whose text field is open.
fn draft(platform: &Platform) -> ThreadId {
    let mut open = cards(platform).into_iter().filter(|c| c.draft.is_some());
    let card = open.next().expect("an open text field");
    assert!(open.next().is_none(), "more than one text field");
    card.id
}

/// How many open comments the file at `path` has, as lists of files know it.
fn count_in(platform: &Platform, path: &Path) -> Option<FileCount> {
    platform.shell().file_counts(path).next().cloned()
}

/// Comments on the line `line`, counted from one.
fn comment(platform: &mut Platform, id: DocumentId, line: usize, text: &str) -> ThreadId {
    session(platform, id).set_cursor(TextPoint::new(line, 1));
    execute(platform, COMMAND_ADD).unwrap();
    let thread = draft(platform);
    send(platform, PaneEvent::Submit(thread.clone(), text.into()));
    thread
}

/// Ends the session as closing the window does.
fn end(platform: Platform) {
    if let Some(shutdown) = platform.begin_shutdown() {
        shutdown.shutdown(Duration::from_secs(10)).unwrap();
    }
}

#[test]
fn a_comment_is_found_again_after_the_file_was_changed_elsewhere() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    session(&platform, id).set_cursor(TextPoint::new(7, 9));
    assert_eq!(pane(&platform).target, Ok("Line 7".into()));
    execute(&mut platform, COMMAND_ADD).unwrap();
    assert!(platform.shell().is_view_shown(VIEW_COMMENTS));
    let thread = draft(&platform);
    assert_eq!(pane(&platform).focus.unwrap().0, thread);
    // Nothing is said yet, so nothing is kept.
    let refused = try_send(
        &mut platform,
        PaneEvent::Submit(thread.clone(), " \n".into()),
    );
    assert!(refused.is_err());
    let text = "Why this name?\nIt is not a question.";
    send(&mut platform, PaneEvent::Submit(thread, text.into()));
    let request = platform.shell_mut().take_focus_request();
    assert_eq!(request, Some(FocusTarget::DocumentEditor));
    let written = |code| vec![(6..7, code, vec![text.to_owned()])];
    assert_eq!(listed(&platform), written(Code::Same));
    end(platform);

    // The repository holds nothing of it.
    let [(file, kept)] = &fixture.threads()[..] else {
        panic!("one thread")
    };
    assert!(file.starts_with(&fixture.state));
    assert_eq!(kept["path"], "src/main.rs");
    assert_eq!(kept["lines"]["line"], 7);
    assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 2);

    // Another branch, for example, has more lines and another name.
    let changed = TEXT
        .replace("fn first", "// Starts.\n// Ends.\nfn first")
        .replace("let question = ", "let old_question = ");
    fs::write(fixture.main(), changed).unwrap();
    let mut platform = fixture.platform();
    open(&mut platform, &fixture.main());
    settle(&mut platform, "the comment is found", |platform| {
        listed(platform) == [(8..9, Code::Changed, vec![text.to_owned()])]
    });
    let [card] = &cards(&platform)[..] else {
        panic!("one comment")
    };
    assert_eq!(card.code, ["    let question = remember_the_question();"]);
    // Opening the file changed nothing about the comment.
    end(platform);
    assert_eq!(fixture.threads()[0].1["lines"]["line"], 7);
}

#[test]
fn a_comment_follows_edits_and_is_kept_with_the_saved_file() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    comment(&mut platform, id, 3, "Too early");
    let tints = |platform: &Platform| {
        let shell = platform.shell();
        let session = shell.document(id).unwrap().provider.analysis_session();
        (session.unwrap().line_tints().iter())
            .flat_map(|tints| tints.iter())
            .map(|LineTint { lines, strong, .. }| (lines.clone(), *strong))
            .collect::<Vec<_>>()
    };
    assert_eq!(tints(&platform), [(2..3, true)]);
    // Git marks the changed lines as soon as it has read them.
    let marks = |platform: &Platform| {
        (session(platform, id).gutter_marks().iter())
            .filter(|placed| matches!(placed.mark.shape, GutterShape::Icon(_)))
            .map(|placed| (placed.mark.line, placed.mark.description.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(marks(&platform), [(3, "Too early".to_owned())]);
    edit(&mut platform, id, |text| {
        text.replace("    report(answer);", "    wait();\n    report(answer);")
    });
    edit(&mut platform, id, |text| {
        text.replace("report(answer)", "report(answer, now)")
    });
    assert_eq!(
        listed(&platform),
        [(3..4, Code::Changed, vec!["Too early".into()])]
    );
    assert_eq!(tints(&platform).len(), 1);
    assert_eq!(tints(&platform)[0].0, 3..4);
    assert_eq!(marks(&platform)[0].0, 4);
    save(&mut platform, id);

    // Deleted lines take the comment out of the text, and undo returns it.
    let with = session(&platform, id).text().to_string();
    edit(&mut platform, id, |text| {
        text.replace("    report(answer, now);\n", "")
    });
    assert_eq!((tints(&platform), marks(&platform)), (vec![], vec![]));
    assert_eq!(cards(&platform)[0].state, Code::Missing);
    edit(&mut platform, id, |_| with.clone());
    assert_eq!(cards(&platform)[0].rows, 3..4);
    edit(&mut platform, id, |text| {
        text.replace("    report(answer, now);\n", "")
    });
    save(&mut platform, id);
    end(platform);
    let kept = &fixture.threads()[0].1;
    assert_eq!(kept["lines"]["line"], 4);
    assert_eq!(kept["lines"]["code"][0], "    report(answer, now);");
    assert_eq!(kept["original"][0], "    report(answer);");
    assert_eq!(kept["deleted"], true);
}

#[test]
fn a_comment_is_answered_settled_and_deleted() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    let thread = comment(&mut platform, id, 3, "Is this right?");
    // The command replies where there is a comment already.
    comment(&mut platform, id, 3, "It is not");
    let texts = |platform: &Platform| listed(platform)[0].2.clone();
    assert_eq!(texts(&platform), ["Is this right?", "It is not"]);
    let marks = session(&platform, id).gutter_marks();
    assert_eq!(marks[0].mark.description, "Is this right? (1 reply)");
    let second = cards(&platform)[0].entries[1].clone();
    assert!(second.own && second.author == "You" && second.when == "just now");
    send(
        &mut platform,
        PaneEvent::Rewrite(thread.clone(), second.written),
    );
    assert_eq!(cards(&platform)[0].draft.clone().unwrap().text, "It is not");
    send(
        &mut platform,
        PaneEvent::Submit(thread.clone(), "It is".into()),
    );
    assert_eq!(texts(&platform), ["Is this right?", "It is"]);

    execute(&mut platform, COMMAND_RESOLVE).unwrap();
    assert_eq!((cards(&platform).len(), pane(&platform).hidden), (0, 1));
    // A new comment on the same line is another one.
    let other = comment(&mut platform, id, 3, "Another matter");
    assert_ne!(other, thread);
    send(&mut platform, PaneEvent::ShowResolved(true));
    assert_eq!((cards(&platform).len(), pane(&platform).hidden), (2, 0));
    send(&mut platform, PaneEvent::Resolve(thread.clone(), false));
    assert!(cards(&platform).iter().all(|card| !card.resolved));

    let delete = |platform: &mut Platform, thread: &ThreadId, agreed| {
        let cards = cards(platform);
        let card = cards.iter().find(|card| card.id == *thread).unwrap();
        let written = card.entries[0].written;
        send(platform, PaneEvent::Delete(thread.clone(), written));
        let question = platform.shell_mut().take_confirmation().unwrap();
        platform.answer_confirmation(&question, agreed);
    };
    delete(&mut platform, &other, false);
    assert_eq!(cards(&platform).len(), 2);
    delete(&mut platform, &other, true);
    delete(&mut platform, &thread, true);
    assert_eq!(texts(&platform), ["It is"]);
    delete(&mut platform, &thread, true);
    assert_eq!(cards(&platform), []);
    end(platform);
    assert!(fixture.threads().is_empty());
}

#[test]
fn a_reply_that_another_program_writes_shows_up() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    comment(&mut platform, id, 3, "What does it report?");
    settle(&mut platform, "the comment is written", |_| {
        !fixture.threads().is_empty()
    });
    let (file, mut thread) = fixture.threads().remove(0);
    let reply = serde_json::json!({
        "author": { "assistant": "Claude" },
        "written": "2026-01-02T03:04:05Z",
        "text": "The `answer`.",
    });
    thread["entries"].as_array_mut().unwrap().push(reply);
    fs::write(&file, thread.to_string()).unwrap();
    settle(&mut platform, "the reply is listed", |platform| {
        listed(platform)[0].2.len() == 2
    });
    let reply = cards(&platform)[0].entries[1].clone();
    assert_eq!((reply.author.as_str(), reply.own), ("Claude", false));

    // Its links lead to the files of the repository and to the web.
    let follow = |link: &str| PaneEvent::Follow(link.into());
    send(&mut platform, follow("https://example.com/answer"));
    let request = platform.shell_mut().take_desktop_request();
    let web = DesktopRequest::Browse("https://example.com/answer".into());
    assert_eq!(request, Some(web));
    send(&mut platform, follow("src/lost.rs:1"));
    settle(&mut platform, "the missing file is told", |platform| {
        platform.shell().status() == "There is no file src/lost.rs"
    });
    send(&mut platform, follow("src/other.rs:2"));
    platform.flush_requests().unwrap();
    settle(&mut platform, "the link is followed", |platform| {
        let document = platform.shell().active_document().unwrap();
        document.resource == fixture.other().to_str().unwrap()
            && jumped(platform) == Some(TextPoint::new(2, 1))
    });
    open(&mut platform, &fixture.main());

    // What is torn is named, and the others stay usable.
    fs::write(file.with_file_name("torn.json"), "{").unwrap();
    settle(&mut platform, "the problem is told", |platform| {
        pane(platform).problems.len() == 1
    });
    assert_eq!(cards(&platform).len(), 1);
    fs::remove_file(&file).unwrap();
    settle(&mut platform, "the comment is gone", |platform| {
        cards(platform).is_empty()
    });
}

#[test]
fn text_that_was_not_submitted_is_there_after_a_restart() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    let answered = comment(&mut platform, id, 3, "Said");
    send(&mut platform, PaneEvent::Reply(answered.clone()));
    send(
        &mut platform,
        PaneEvent::Typed(answered.clone(), "Half a reply".into()),
    );
    session(&platform, id).set_cursor(TextPoint::new(7, 1));
    execute(&mut platform, COMMAND_ADD).unwrap();
    let new = pane(&platform).focus.unwrap().0;
    send(
        &mut platform,
        PaneEvent::Typed(new.clone(), "Half a comment".into()),
    );
    // Escape keeps what was typed. An empty field goes away.
    send(&mut platform, PaneEvent::Leave(new.clone()));
    session(&platform, id).set_cursor(TextPoint::new(1, 1));
    execute(&mut platform, COMMAND_ADD).unwrap();
    let empty = pane(&platform).focus.unwrap().0;
    assert_eq!(cards(&platform).len(), 3);
    send(&mut platform, PaneEvent::Leave(empty));
    assert_eq!(cards(&platform).len(), 2);
    end(platform);
    assert_eq!(fixture.threads().len(), 1);

    let mut platform = fixture.platform();
    open(&mut platform, &fixture.main());
    let drafts = |platform: &Platform| {
        (cards(platform).into_iter())
            .filter_map(|card| Some((card.id, card.draft?.text)))
            .collect::<Vec<_>>()
    };
    let expected = [
        (answered.clone(), "Half a reply".to_owned()),
        (new.clone(), "Half a comment".to_owned()),
    ];
    settle(&mut platform, "the texts are back", |platform| {
        drafts(platform) == expected
    });
    send(
        &mut platform,
        PaneEvent::Submit(new.clone(), "A comment".into()),
    );
    send(&mut platform, PaneEvent::Discard(answered));
    assert_eq!(drafts(&platform), []);
    assert_eq!(listed(&platform)[1].2, ["A comment"]);
}

#[test]
fn comments_on_all_files_are_listed_and_opened() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let main = open(&mut platform, &fixture.main());
    comment(&mut platform, main, 7, "In main");
    let other = open(&mut platform, &fixture.other());
    comment(&mut platform, other, 2, "In other");
    assert_eq!(listed(&platform).len(), 1);
    end(platform);

    // The other file changes while nobody looks.
    fs::write(
        fixture.main(),
        format!("//! Main\n{}", TEXT.replace("fn second", "fn last")),
    )
    .unwrap();
    let mut platform = fixture.platform();
    open(&mut platform, &fixture.other());
    assert!(platform.activate_view(&ViewId::literal(VIEW_COMMENTS)));
    send(&mut platform, PaneEvent::Show(Scope::All));
    settle(&mut platform, "both files are looked through", |platform| {
        (listed(platform).iter().map(|(rows, ..)| rows.clone())).eq([7..8, 1..2])
    });
    let files = pane(&platform).files;
    let paths: Vec<_> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, ["src/main.rs", "src/other.rs"]);

    let thread = files[0].cards[0].id.clone();
    send(&mut platform, PaneEvent::Open(thread.clone()));
    platform.flush_requests().unwrap();
    settle(&mut platform, "the caret is at the comment", |platform| {
        let document = platform.shell().active_document().unwrap();
        document.resource == fixture.main().to_str().unwrap()
            && jumped(platform) == Some(TextPoint::new(8, 1))
    });
    assert_eq!(pane(&platform).active, Some(thread));

    execute(&mut platform, COMMAND_COPY).unwrap();
    let copied = std::iter::from_fn(|| platform.shell_mut().take_desktop_request())
        .find_map(|request| match request {
            DesktopRequest::Copy(text) => Some(text),
            _ => None,
        })
        .unwrap();
    let expected = "\
## src/main.rs:8

```
    let question = remember_the_question();
```

**You**: In main

## src/other.rs:2

```
fn third_function() {}
```

**You**: In other

";
    assert_eq!(copied, expected);
}

#[test]
fn files_tell_how_many_open_comments_they_have() {
    let fixture = Fixture::new();
    let (main, other) = (fixture.main(), fixture.other());
    let words = |platform: &Platform, file: &Path| count_in(platform, file).map(|it| it.words());
    let follow = |platform: &mut Platform, file: &Path| {
        let args = serde_json::json!({ "file": file });
        platform.execute(&CommandId::literal(COMMAND_SHOW), Some(&args))
    };
    let mut platform = fixture.platform();
    let id = open(&mut platform, &main);
    assert_eq!(count_in(&platform, &main), None);
    let later = comment(&mut platform, id, 7, "Later");
    comment(&mut platform, id, 3, "First");
    let both = count_in(&platform, &main).unwrap();
    assert_eq!(
        (both.words(), both.tone),
        ("2 comments".into(), Tone::Muted)
    );
    assert_eq!(both.command, CommandId::literal(COMMAND_SHOW));

    // Git > Changes tells it at the end, which a narrow view shows.
    let directory = serde_json::json!({ "directory": fixture.root });
    let open_project = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    platform.execute(&open_project, Some(&directory)).unwrap();
    let detail = |platform: &Platform| {
        let Some(ViewContent::Tree(changes)) =
            platform.view_content(&ViewId::literal("git.changes"))
        else {
            panic!("a tree")
        };
        let rows = changes.visible();
        let main = rows.iter().find(|(_, row)| row.label == "main.rs");
        main.and_then(|(_, row)| row.detail.clone())
    };
    settle(&mut platform, "the changes are listed", |platform| {
        detail(platform).is_some()
    });
    assert_eq!(detail(&platform).as_deref(), Some("src · 2 comments"));

    // It leads to the first of them from another file.
    open(&mut platform, &other);
    follow(&mut platform, &main).unwrap();
    platform.flush_requests().unwrap();
    assert_eq!(platform.shell().active_document().unwrap().id, id);
    assert_eq!(jumped(&platform), Some(TextPoint::new(3, 1)));

    send(&mut platform, PaneEvent::Resolve(later, true));
    assert_eq!(words(&platform, &main).as_deref(), Some("1 comment"));
    end(platform);

    // The next session knows it before the file is open.
    let mut platform = fixture.platform();
    open(&mut platform, &other);
    settle(&mut platform, "the comments are read", |platform| {
        words(platform, &main).as_deref() == Some("1 comment")
    });
    assert_eq!(count_in(&platform, &other), None);
    let error = follow(&mut platform, &other).unwrap_err();
    assert_eq!(error.to_string(), "This file has no open comments");
}

#[test]
fn the_comments_of_a_file_are_visited_in_order() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    assert!(execute(&mut platform, COMMAND_NEXT).is_err());
    for line in [7, 3] {
        comment(&mut platform, id, line, "Look");
    }
    let visited = |platform: &mut Platform, command| {
        execute(platform, command).unwrap();
        platform.flush_requests().unwrap();
        jumped(platform).unwrap().line
    };
    session(&platform, id).set_cursor(TextPoint::new(1, 1));
    let forward = [(); 3].map(|()| visited(&mut platform, COMMAND_NEXT));
    assert_eq!(forward, [3, 7, 3]);
    let back = [(); 2].map(|()| visited(&mut platform, COMMAND_PREVIOUS));
    assert_eq!(back, [7, 3]);
}

#[test]
fn a_comment_moves_to_other_lines_and_other_files() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    let thread = comment(&mut platform, id, 3, "Keep me");
    // Whole selected lines end before the first character of the next one.
    let start = TEXT.find("fn second").unwrap();
    let end_of_line = TEXT.find("    repeat").unwrap();
    session(&platform, id).set_selection(TextPoint::new(8, 1), start..end_of_line);
    assert_eq!(pane(&platform).target, Ok("Lines 6–7".into()));
    send(&mut platform, PaneEvent::Attach(thread.clone()));
    assert_eq!(cards(&platform)[0].rows, 5..7);
    let other = open(&mut platform, &fixture.other());
    session(&platform, other).set_cursor(TextPoint::new(2, 1));
    send(&mut platform, PaneEvent::Attach(thread));
    assert_eq!(
        listed(&platform),
        [(1..2, Code::Changed, vec!["Keep me".into()])]
    );
    end(platform);
    assert_eq!(fixture.threads()[0].1["path"], "src/other.rs");
}

#[test]
fn comments_go_along_with_closed_files_that_are_renamed() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    for file in [fixture.other(), fixture.main()] {
        let id = open(&mut platform, &file);
        comment(&mut platform, id, 2, "Keep me");
        platform.close_document(id);
    }
    // The file, then the folder with both.
    for (from, to, expected) in [
        ("src/other.rs", "src/one.rs", ["src/main.rs", "src/one.rs"]),
        ("src", "source", ["source/main.rs", "source/one.rs"]),
        (
            "source/one.rs",
            "source/main.rs.old",
            ["source/main.rs", "source/main.rs.old"],
        ),
        (
            "source/main.rs",
            "first.rs",
            ["first.rs", "source/main.rs.old"],
        ),
    ] {
        let (from, to) = (fixture.root.join(from), fixture.root.join(to));
        fs::rename(&from, &to).unwrap();
        platform.shell_mut().files_moved(vec![(from, to)]);
        platform.flush_requests().unwrap();
        settle(&mut platform, "the comments have the new paths", |_| {
            let mut paths: Vec<_> = (fixture.threads().iter())
                .map(|(_, thread)| thread["path"].as_str().unwrap().to_owned())
                .collect();
            paths.sort();
            paths == expected
        });
    }
    end(platform);
}

#[test]
fn the_assistant_answers_in_the_comment() {
    let fixture = Fixture::new();
    fixture.answer_with(
        r#"
read -r question
echo "$question" > question
echo '{"type":"assistant","message":{"content":[{"type":"tool_use","input":{"pattern":"report"}}]}}'
until [ -e go ]; do sleep 0.05; done
echo '{"type":"result","structured_output":{"answer":"It `prints`."},"total_cost_usd":0.0123}'
"#,
    );
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    assert_eq!(pane(&platform).assistant.as_deref(), Some("Claude"));
    comment(&mut platform, id, 7, "A note on the question");
    edit(&mut platform, id, |text| format!("// Not saved\n{text}"));
    session(&platform, id).set_cursor(TextPoint::new(4, 1));
    execute(&mut platform, COMMAND_ADD).unwrap();
    let thread = draft(&platform);
    let text = "What does `report` do?".to_owned();
    send(&mut platform, PaneEvent::SubmitAndAsk(thread.clone(), text));
    // The card says what the assistant does.
    let asked = |platform: &Platform| cards(platform)[0].asked.clone();
    settle(&mut platform, "the assistant searches", |platform| {
        asked(platform) == Some(Asked::Working("Claude (sonnet) looks for “report”…".into()))
    });
    assert!(execute(&mut platform, COMMAND_ASK).is_err());
    fs::write(fixture.state.join("go"), "").unwrap();
    settle(&mut platform, "the answer is there", |platform| {
        cards(platform)[0].entries.len() == 2
    });
    let [question, answer] = &cards(&platform)[0].entries[..] else {
        panic!("a question and an answer")
    };
    assert!(question.own && !answer.own);
    assert_eq!(
        (answer.author.as_str(), answer.text.as_str()),
        ("Claude (sonnet)", "It `prints`.")
    );
    assert_eq!(asked(&platform), None);
    let status = platform.shell().status();
    assert_eq!(
        status,
        "Claude (sonnet) answered at src/main.rs:4, worth $0.012"
    );

    // It gets the code as it is in the editor, and what else was said there.
    let question = fs::read_to_string(fixture.state.join("question")).unwrap();
    let question: serde_json::Value = serde_json::from_str(&question).unwrap();
    let question = question["message"]["content"].as_str().unwrap();
    for part in [
        "`src/main.rs`",
        "not saved yet",
        "\n     1 // Not saved\n",
        "\n>    4     report(answer);\n",
        "\nThe programmer wrote:\nWhat does `report` do?\n",
        "\nLine 8:\nA note on the question\n",
    ] {
        assert!(question.contains(part), "{part:?} in {question}");
    }
    let place = fs::read_to_string(fixture.state.join("place")).unwrap();
    assert_eq!(Path::new(place.trim()), fixture.root);
    // The user has to say something before it can answer again.
    assert!(execute(&mut platform, COMMAND_ASK).is_err());
    end(platform);
    let threads = fixture.threads();
    let kept = threads
        .iter()
        .find(|(_, kept)| kept["entries"].as_array().unwrap().len() == 2);
    let author = &kept.unwrap().1["entries"][1]["author"];
    assert_eq!(
        *author,
        serde_json::json!({ "assistant": "Claude (sonnet)" })
    );
}

#[test]
fn a_question_without_an_answer_can_be_asked_again() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    let thread = comment(&mut platform, id, 3, "What does it report?");
    // Nobody answers before the user chose who does.
    assert_eq!(pane(&platform).assistant, None);
    assert!(execute(&mut platform, COMMAND_ASK).is_err());
    fixture.answer_with("echo 'Log in first' >&2\nexit 1\n");
    settle(&mut platform, "the settings are read", |platform| {
        pane(platform).assistant.is_some()
    });
    let asked = |platform: &Platform| cards(platform)[0].asked.clone();
    execute(&mut platform, COMMAND_ASK).unwrap();
    settle(&mut platform, "the reason is told", |platform| {
        asked(platform) == Some(Asked::Failed("Log in first".into()))
    });
    fixture.answer_with("echo $$ > process\nread -r question\nsleep 60\n");
    send(&mut platform, PaneEvent::Ask(thread.clone()));
    let process = fixture.state.join("process");
    settle(&mut platform, "the question is put", |_| {
        fs::read_to_string(&process).is_ok_and(|text| text.ends_with('\n'))
    });
    let working = Asked::Working("Claude (sonnet) reads the code…".into());
    assert_eq!(asked(&platform), Some(working));
    send(&mut platform, PaneEvent::StopAsking(thread));
    assert_eq!(asked(&platform), None);
    let process = fs::read_to_string(&process).unwrap();
    let process = Path::new("/proc").join(process.trim());
    settle(&mut platform, "the program has ended", |_| {
        !process.exists()
    });
    assert_eq!(cards(&platform)[0].entries.len(), 1);
}

/// Remarks on the first line of the first file of each question. The files
/// `question.N` have the questions, and `go` lets the answers through.
const REVIEWER: &str = r##"
read -r question
echo "$question" > "question.$$"
file=$(echo "$question" | grep -o '## [^\\]*' | head -1 | cut -c4-)
until [ -e go ]; do sleep 0.05; done
case "$file" in
  "$(cat refused 2>/dev/null)") echo 'The limit is reached' >&2; exit 1;;
esac
critical=false
[ "$file" = src/other.rs ] && critical=true
echo '{"type":"result","structured_output":{"remarks":[{"file":"'"$file"'","first_line":2,
"last_line":2,"text":"Wrong here.","critical":'$critical'}]},"total_cost_usd":0.05}' | tr -d '\n'
echo
"##;

impl Fixture {
    /// Adds a module with as much text as one question takes.
    fn add_module(&self) {
        fs::create_dir(self.root.join("src/git")).unwrap();
        let text = "// A line of the module\n".repeat(4_266);
        fs::write(self.root.join("src/git.rs"), text).unwrap();
        fs::write(self.root.join("src/git/marks.rs"), "// One\n// Two\n").unwrap();
    }

    /// The questions that were put, with the files that they are about.
    fn questions(&self) -> Vec<(Vec<String>, String)> {
        let files = fs::read_dir(&self.state).unwrap().map(|file| file.unwrap());
        let mut questions: Vec<_> = files
            .filter(|file| file.file_name().to_string_lossy().starts_with("question."))
            .filter_map(|file| {
                let text = fs::read_to_string(file.path()).ok()?;
                let question: serde_json::Value = serde_json::from_str(&text).ok()?;
                let text = question["message"]["content"].as_str().unwrap().to_owned();
                let about = text.lines().filter_map(|line| line.strip_prefix("## "));
                Some((about.map(str::to_owned).collect(), text))
            })
            .collect();
        questions.sort();
        questions
    }
}

fn dialog(platform: &Platform) -> Option<ChooserModel> {
    let view = platform.shell().active_view(ViewLocation::Dialog)?;
    assert_eq!(view.as_str(), VIEW_REVIEW);
    match platform.view_content(view)? {
        ViewContent::Chooser(model) => Some(model),
        _ => panic!("a list to choose from"),
    }
}

/// The entries of the dialog, once the project was looked through.
fn choices(platform: &mut Platform) -> Vec<(String, String)> {
    settle(platform, "the code is listed", |platform| {
        dialog(platform).is_some_and(|model| !model.busy)
    });
    (dialog(platform).unwrap().rows.iter())
        .map(|row| (row.label.clone(), row.note.clone()))
        .collect()
}

fn in_dialog(platform: &mut Platform, event: ViewEvent) -> Result<(), CommandError> {
    let dialog = ViewTarget::View(ViewId::literal(VIEW_REVIEW));
    platform.view_event(&dialog, event)?;
    platform.flush_requests()
}

fn open_dialog(platform: &mut Platform) {
    send(platform, PaneEvent::Review(Reviewed::Code));
    platform.flush_requests().unwrap();
}

#[test]
fn the_assistant_reviews_the_code_that_the_user_chooses() {
    let fixture = Fixture::new();
    fixture.add_module();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    // Without an assistant there is nothing to choose.
    assert_eq!(pane(&platform).assistant, None);
    assert!(execute(&mut platform, COMMAND_REVIEW_CODE).is_err());
    fixture.answer_with(REVIEWER);
    settle(&mut platform, "the settings are read", |platform| {
        pane(platform).assistant.is_some()
    });
    assert_eq!(pane(&platform).reviews, Some(Reviewed::Code));
    comment(&mut platform, id, 3, "On purpose");
    edit(&mut platform, id, |text| format!("// Not saved\n{text}"));

    execute(&mut platform, COMMAND_REVIEW_CODE).unwrap();
    platform.flush_requests().unwrap();
    let entry = |label: &str, note: &str| (label.to_owned(), note.to_owned());
    assert_eq!(
        choices(&mut platform),
        [
            entry("main.rs", "src"),
            entry("repository", "the whole project")
        ]
    );
    in_dialog(&mut platform, ViewEvent::FilterChanged("srgit".into())).unwrap();
    assert_eq!(
        choices(&mut platform)[..2],
        [entry("git", "src"), entry("git.rs", "src")]
    );
    in_dialog(&mut platform, ViewEvent::FilterChanged(String::new())).unwrap();
    let everything = dialog(&platform).unwrap().rows[1].detail.clone();
    assert_eq!(everything, "4 files, about $0.33");
    in_dialog(&mut platform, ViewEvent::RowActivate(1)).unwrap();
    assert_eq!(dialog(&platform), None);
    assert!(platform.shell().is_view_shown(VIEW_COMMENTS));
    settle(&mut platform, "both questions are put", |_| {
        fixture.questions().len() == 2
    });
    let working = "Claude (sonnet) reviews the project: 0 of 2 parts are done…";
    assert_eq!(pane(&platform).review, Some(Asked::Working(working.into())));
    // One review at a time is enough.
    assert!(execute(&mut platform, COMMAND_REVIEW_CODE).is_err());
    fs::write(fixture.state.join("go"), "").unwrap();
    let result = "Claude (sonnet) has 2 remarks on the project, worth $0.100";
    settle(&mut platform, "the review is over", |platform| {
        pane(platform).review == Some(Asked::Done(result.into()))
    });
    assert_eq!(platform.shell().status(), result);
    // The result stays until the user has read it. Another review can start.
    execute(&mut platform, COMMAND_REVIEW_CODE).unwrap();
    send(&mut platform, PaneEvent::StopReview);
    assert_eq!(pane(&platform).review, None);

    let questions = fixture.questions();
    let files: Vec<_> = questions.iter().map(|(files, _)| files.join(" ")).collect();
    assert_eq!(
        files,
        ["src/git.rs src/git/marks.rs", "src/main.rs src/other.rs"]
    );
    for part in [
        "## src/main.rs\n\nThe file has changes that are not saved yet",
        "\n     1 // Not saved\n     2 fn first() {\n",
        "\nsrc/main.rs:3 (open)\n\nThe programmer wrote:\nOn purpose\n",
    ] {
        assert!(
            questions[1].1.contains(part),
            "{part:?} in {}",
            questions[1].1
        );
    }
    assert_eq!(pane(&platform).scope, Scope::All);
    let said: Vec<_> = (pane(&platform).files.iter())
        .map(|file| (file.path.clone(), file.cards.len()))
        .collect();
    let said_on = |path: &str, count| (path.to_owned(), count);
    assert_eq!(said, [said_on("src/git.rs", 1), said_on("src/main.rs", 2)]);
}

#[test]
fn a_review_goes_on_after_a_failure() {
    let fixture = Fixture::new();
    fixture.add_module();
    fixture.answer_with(REVIEWER);
    fs::write(fixture.state.join("refused"), "src/main.rs").unwrap();
    fs::write(fixture.state.join("go"), "").unwrap();
    let mut platform = fixture.platform();
    open(&mut platform, &fixture.other());
    // Enter counts although nothing is listed yet.
    open_dialog(&mut platform);
    in_dialog(&mut platform, ViewEvent::FilterChanged("src".into())).unwrap();
    in_dialog(&mut platform, ViewEvent::InputSubmitted("src".into())).unwrap();
    let failed = "The limit is reached (1 of 2 parts are done)";
    settle(&mut platform, "one part has failed", |platform| {
        pane(platform).review == Some(Asked::Failed(failed.into()))
    });
    assert_eq!(cards(&platform).len(), 1);
    fs::remove_file(fixture.state.join("refused")).unwrap();
    send(&mut platform, PaneEvent::ReviewAgain);
    let result = "Claude (sonnet) has 2 remarks on src/, worth $0.100";
    settle(&mut platform, "the review is over", |platform| {
        pane(platform).review == Some(Asked::Done(result.into()))
    });
    // What was reviewed is not reviewed again.
    assert_eq!(fixture.questions().len(), 3);
    assert_eq!(cards(&platform).len(), 2);

    // A review that is stopped says nothing more.
    fs::remove_file(fixture.state.join("go")).unwrap();
    open_dialog(&mut platform);
    choices(&mut platform);
    in_dialog(&mut platform, ViewEvent::RowActivate(0)).unwrap();
    settle(&mut platform, "the question is put", |_| {
        fixture.questions().len() == 4
    });
    let working = "Claude (sonnet) reads the code…";
    assert_eq!(pane(&platform).review, Some(Asked::Working(working.into())));
    send(&mut platform, PaneEvent::StopReview);
    assert_eq!(pane(&platform).review, None);
    fs::write(fixture.state.join("go"), "").unwrap();
    platform.wait(Duration::from_millis(200));
    platform.pump();
    assert_eq!(cards(&platform).len(), 2);
}

#[test]
fn a_hidden_file_is_told_only_when_the_user_opened_it() {
    let fixture = Fixture::new();
    fixture.answer_with(REVIEWER);
    fs::write(fixture.state.join("go"), "").unwrap();
    let hidden = fixture.root.join(".env");
    let outside = fixture.state.join(".secrets/key.rs");
    fs::create_dir(outside.parent().unwrap()).unwrap();
    for path in [&hidden, &outside] {
        fs::write(path, "// Keys\nKEY=1\n").unwrap();
    }
    let mut platform = fixture.platform();
    let refused = "Claude gets no hidden files";
    let add = "Add .env to assistant.hidden-files in the settings if it may read it.";
    for (path, reason) in [
        // The folders around a file outside of projects count, too.
        (&outside, format!("{refused} outside of projects")),
        (&hidden, format!("{refused}. {add}")),
    ] {
        let id = open(&mut platform, path);
        let thread = comment(&mut platform, id, 2, "Is it safe?");
        send(&mut platform, PaneEvent::Ask(thread));
        assert_eq!(
            cards(&platform)[0].asked,
            Some(Asked::Failed(reason.clone()))
        );
        open_dialog(&mut platform);
        choices(&mut platform);
        let error = in_dialog(&mut platform, ViewEvent::RowActivate(0)).unwrap_err();
        assert!(error.to_string().contains(&reason), "{error}");
    }
    assert_eq!(fixture.questions(), []);

    fixture.open_to_claude(&[".env"]);
    settle(&mut platform, "the settings are read", |platform| {
        let assistant = platform.services().get::<Assistant>().unwrap();
        assistant.may_see(".env").is_ok()
    });
    in_dialog(&mut platform, ViewEvent::RowActivate(0)).unwrap();
    settle(&mut platform, "the file is reviewed", |platform| {
        cards(platform).len() == 2
    });
    assert!(fixture.questions()[0].1.contains("KEY=1"));
}

#[test]
fn a_critical_remark_on_selected_lines_stands_out() {
    let fixture = Fixture::new();
    fixture.answer_with(REVIEWER);
    fs::write(fixture.state.join("go"), "").unwrap();
    let mut platform = fixture.platform();
    let main = open(&mut platform, &fixture.main());
    comment(&mut platform, main, 1, "Fine");
    let id = open(&mut platform, &fixture.other());
    session(&platform, id).set_selection(TextPoint::new(2, 23), 9..31);
    open_dialog(&mut platform);
    assert_eq!(
        choices(&mut platform)[..2],
        [
            ("Line 2".to_owned(), "src/other.rs".to_owned()),
            ("other.rs".to_owned(), "src".to_owned()),
        ]
    );
    in_dialog(&mut platform, ViewEvent::RowActivate(0)).unwrap();
    settle(&mut platform, "the remark is there", |platform| {
        cards(platform).len() == 1
    });
    let [(_, question)] = &fixture.questions()[..] else {
        panic!("one question")
    };
    assert!(
        question.ends_with("## src/other.rs\n\n     2 fn third_function() {}\n"),
        "{question}"
    );
    // It is on the file in front, so the others are not listed.
    assert_eq!(pane(&platform).scope, Scope::File);
    assert!(cards(&platform)[0].critical);
    settle(&mut platform, "its line is found", |platform| {
        let tints = session(platform, id).line_tints();
        let tones = tints.iter().flat_map(|tints| tints.iter());
        tones
            .map(|tint| (tint.lines.clone(), tint.tone))
            .eq([(1..2, Tone::Error)])
    });
    let count = count_in(&platform, &fixture.other()).unwrap();
    assert_eq!((count.count, count.tone), (1, Tone::Error));
    // Files with such remarks come first until they are settled.
    let order = |platform: &Platform| {
        (pane(platform).files.iter())
            .map(|file| file.path.clone())
            .collect::<Vec<_>>()
    };
    send(&mut platform, PaneEvent::Show(Scope::All));
    assert_eq!(order(&platform), ["src/other.rs", "src/main.rs"]);
    send(&mut platform, PaneEvent::ShowResolved(true));
    let critical = cards(&platform)[0].id.clone();
    send(&mut platform, PaneEvent::Resolve(critical, true));
    assert_eq!(order(&platform), ["src/main.rs", "src/other.rs"]);
}
