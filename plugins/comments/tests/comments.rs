//! The Comments module through the platform's public API, with real files, a
//! real repository and a real folder that keeps the comments.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_assistant::{Assistant, AssistantModule};
use retrowork_comments::{
    COMMAND_ADD, COMMAND_ASK, COMMAND_COPY, COMMAND_NEXT, COMMAND_PREVIOUS, COMMAND_RESOLVE,
    COMMAND_REVIEW, COMMAND_REVIEW_CODE, COMMAND_SHOW, COMMAND_SHOW_UNREAD, COMMAND_UNASKED,
    Comments, CommentsModule, Remark, ThreadId, Topic, VIEW_COMMENTS, VIEW_REVIEW,
    pane::{Asked, Card, Code, PaneEvent, PaneModel, Reviewed, Scope},
};
use retrowork_editor::{COMMAND_SAVE, DOCUMENT_SOURCE, EditorModule};
use retrowork_platform::{
    ChooserModel, CommandError, CommandId, DesktopRequest, DiagnosticDetails, DocumentId,
    DocumentKind, FieldInput, FieldValue, FileCount, FocusTarget, GutterShape, NativeValue,
    Platform, PlatformBuilder, Severity, TextPoint, Tone, ViewContent, ViewEvent, ViewId,
    ViewLocation, ViewTarget,
    document_session::{DocumentSession, LineTint, SourceEvent},
    review::ReviewFile,
    test_support::write_script,
};
use retrowork_projects::{Diagnostic, Location, ProjectWorkspace, ProjectsModule};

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
        loaded(self.modules())
    }

    /// A platform with Git as well, which shows the changes that the assistant reviews.
    fn platform_with_git(&self) -> Platform {
        loaded(self.modules().module(retrowork_git::GitModule))
    }

    fn modules(&self) -> PlatformBuilder {
        Platform::builder()
            .user_settings(self.settings())
            .module(AssistantModule)
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(CommentsModule::with_folder(Some(
                self.state.join("comments"),
            )))
            .state_file(self.state.join("state.json"))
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

/// What the assistant was asked for, as its source in Output tells.
fn purposes(platform: &Platform) -> Vec<String> {
    let view = ViewId::literal(retrowork_assistant::VIEW_REQUESTS);
    let Some(ViewContent::Text(model)) = platform.view_content(&view) else {
        panic!("the requests are lines of text");
    };
    (model.lines.iter().chain(&model.unfinished))
        .filter(|line| line.text.contains(" · Claude ("))
        .filter_map(|line| line.text.split(" · ").nth(1).map(str::to_owned))
        .collect()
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
    assert_eq!(purposes(&platform), ["Answer to a comment"]);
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

    // The icon in the status bar stops it as the card does.
    execute(&mut platform, COMMAND_ASK).unwrap();
    assert!(asked(&platform).is_some());
    execute(&mut platform, retrowork_assistant::COMMAND_STOP).unwrap();
    assert_eq!(asked(&platform), None);
}

/// Remarks on the first line of the first file of each question. The files
/// `question.N` have the questions, and `go` lets the answers through.
const REVIEWER: &str = r##"
printf '%s\n' "$@" > "arguments.$$"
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

    /// What the programs were started with, which has the instructions.
    fn arguments(&self) -> String {
        let files = fs::read_dir(&self.state).unwrap().map(|file| file.unwrap());
        (files.filter(|file| file.file_name().to_string_lossy().starts_with("arguments.")))
            .map(|file| fs::read_to_string(file.path()).unwrap())
            .collect()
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

/// The result of a review once it is over, and whether it kept back earlier remarks.
fn report(platform: &mut Platform) -> (String, bool) {
    settle(platform, "the review is over", |platform| {
        matches!(pane(platform).review, Some(Asked::Done { .. }))
    });
    match pane(platform).review {
        Some(Asked::Done { result, held_back }) => (result, held_back),
        _ => unreachable!(),
    }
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
    assert_eq!(everything, "4 files, about $0.41");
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
    let result = "Claude (sonnet) has 2 new remarks on the project beside 1 earlier remark. It \
                  read 4 files with 4,280 lines for mistakes, concurrency, performance, names, \
                  structure and idiom. That is worth $0.100";
    assert_eq!(report(&mut platform), (result.to_owned(), true));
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
    let result = "Claude (sonnet) has 2 remarks on src/. It read 4 files with 4,279 lines for \
                  mistakes, concurrency, performance, names, structure and idiom. That is worth \
                  $0.100";
    assert_eq!(report(&mut platform), (result.to_owned(), false));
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

    // The icon in the status bar stops it as well, with all its parts.
    fs::remove_file(fixture.state.join("go")).unwrap();
    open_dialog(&mut platform);
    choices(&mut platform);
    in_dialog(&mut platform, ViewEvent::RowActivate(0)).unwrap();
    settle(&mut platform, "the question is put", |_| {
        fixture.questions().len() == 5
    });
    execute(&mut platform, retrowork_assistant::COMMAND_STOP).unwrap();
    assert_eq!(pane(&platform).review, None);
    assert_eq!(purposes(&platform), ["Review of code"; 5]);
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
        in_dialog(&mut platform, ViewEvent::RowActivate(0)).unwrap();
        let failed = Asked::Failed(format!("Nothing was sent. {reason}"));
        settle(&mut platform, "the review tells why", |platform| {
            pane(platform).review == Some(failed.clone())
        });
    }
    assert_eq!(fixture.questions(), []);

    fixture.open_to_claude(&[".env"]);
    settle(&mut platform, "the settings are read", |platform| {
        let assistant = platform.services().get::<Assistant>().unwrap();
        assistant.may_see(".env").is_ok()
    });
    send(&mut platform, PaneEvent::ReviewAgain);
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

/// Remarks 25 times on the first file, unless it is told of earlier remarks.
const THOROUGH: &str = r##"
printf '%s\n' "$@" > "arguments.$$"
read -r question
echo "$question" > "question.$$"
case "$question" in *'made before'*) count=0;; *) count=25;; esac
remarks=$(seq $count | sed 's/.*/{"file":"src\/main.rs","first_line":1,"last_line":1,"topic":"naming","text":"Remark &"}/' | paste -sd,)
echo '{"type":"result","structured_output":{"remarks":[{"file":"src/main.rs","first_line":1,"last_line":1,"topic":"structure","text":"Not asked for"}'"${remarks:+,$remarks}"']}}'
"##;

impl Fixture {
    fn git(&self, arguments: &[&str]) {
        let output = self.try_git(arguments);
        assert!(output.status.success(), "{output:?}");
    }

    fn try_git(&self, arguments: &[&str]) -> Output {
        Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(arguments)
            .current_dir(&self.root)
            .output()
            .unwrap()
    }

    /// Commits the first file with this call in its second line.
    fn commit_call(&self, call: &str) {
        fs::write(self.main(), TEXT.replace("compute_the_answer", call)).unwrap();
        self.git(&["commit", "-am", call]);
    }

    /// Opens the review of the changes and waits until it has `count` files.
    fn open_changes(&self, platform: &mut Platform, count: usize) -> DocumentId {
        let review = DocumentKind::literal("git.review");
        (platform.shell_mut()).open_document(review, self.root.to_string_lossy());
        platform.flush_requests().unwrap();
        settle(platform, "the changes are shown", |platform| {
            changed_files(platform) == count
        });
        platform.shell().active_document().unwrap().id
    }
}

/// Builds the platform and checks that every module was accepted.
fn loaded(modules: PlatformBuilder) -> Platform {
    let platform = modules.build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform
}

/// The files of the review in front.
fn shown_files(platform: &Platform) -> Vec<Arc<ReviewFile>> {
    let document = platform.shell().active_document().unwrap();
    match document.provider.content(platform.shell()) {
        ViewContent::Review(model) => model.files.clone(),
        _ => panic!("a review"),
    }
}

fn changed_files(platform: &Platform) -> usize {
    shown_files(platform).len()
}

/// Has the changes in front reviewed.
fn review_changes(platform: &mut Platform) {
    execute(platform, COMMAND_REVIEW).unwrap();
    platform.flush_requests().unwrap();
    choices(platform);
    in_dialog(platform, ViewEvent::RowActivate(0)).unwrap();
}

/// One remark on the changes, unless there is a file `refused`.
const CHANGES_REVIEWER: &str = r##"
read -r question
echo "$question" > "question.$$"
[ -e refused ] && { echo 'The limit is reached' >&2; exit 1; }
echo '{"type":"result","structured_output":{"remarks":[{"file":"src/main.rs","first_line":2,"last_line":2,"text":"Wrong here."}]},"total_cost_usd":0.05}'
"##;

/// A review of changes tells which files it did not read. What came of it stays if
/// it cannot be repeated.
#[test]
fn a_review_of_changes_tells_what_it_left_out_and_stays_until_it_is_repeated() {
    let fixture = Fixture::new();
    fixture.answer_with(CHANGES_REVIEWER);
    fs::write(fixture.state.join("refused"), "").unwrap();
    let image = fixture.root.join("logo.png");
    for path in [&image, &fixture.root.join("photo.png")] {
        fs::write(path, b"PNG\0").unwrap();
    }
    fixture.git(&["add", "."]);
    fixture.git(&["rm", "--cached", "src/other.rs"]);
    let mut platform = fixture.platform_with_git();
    let refuse = |platform: &mut Platform, reason: &str| {
        let before = pane(platform).review;
        let asked = fixture.questions().len();
        let refused = try_send(platform, PaneEvent::ReviewAgain).unwrap_err();
        assert!(refused.to_string().contains(reason), "{refused}");
        assert_eq!(pane(platform).review, before);
        assert_eq!(fixture.questions().len(), asked);
    };

    // A failure stays while the review is closed.
    let review = fixture.open_changes(&mut platform, 4);
    review_changes(&mut platform);
    settle(&mut platform, "the review has failed", |platform| {
        pane(platform).review == Some(Asked::Failed("The limit is reached".into()))
    });
    platform.close_document(review);
    refuse(&mut platform, "Open the review of your changes first");
    fs::remove_file(fixture.state.join("refused")).unwrap();
    let review = fixture.open_changes(&mut platform, 4);
    send(&mut platform, PaneEvent::ReviewAgain);
    let read = "It read 2 files with 11 lines for mistakes, concurrency, performance, names, \
                structure and idiom. Left out: logo.png and 1 more file (Binary file). That is \
                worth $0.050";
    let result = format!("Claude (sonnet) has 1 remark on the changes. {read}");
    assert_eq!(report(&mut platform), (result, false));

    // So does a result that kept back a remark, also after a commit.
    review_changes(&mut platform);
    let result =
        format!("Claude (sonnet) has 1 new remark on the changes beside 1 earlier remark. {read}");
    assert_eq!(report(&mut platform), (result, true));
    platform.close_document(review);
    refuse(&mut platform, "Open the review of your changes first");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-m", "All"]);
    fixture.open_changes(&mut platform, 0);
    refuse(&mut platform, "There are no changes to review");

    // An image alone is nothing to ask about.
    fs::write(&image, b"PNG\0\0").unwrap();
    settle(&mut platform, "the image has changed", |platform| {
        changed_files(platform) == 1
    });
    let asked = fixture.questions().len();
    review_changes(&mut platform);
    let reason = "Nothing was sent. Left out: logo.png (Binary file)";
    assert_eq!(
        pane(&platform).review,
        Some(Asked::Failed(reason.to_owned()))
    );
    assert_eq!(fixture.questions().len(), asked);
}

/// A file that Git could not merge is reviewed with the lines that the review shows,
/// before and after the user resolved it.
#[test]
fn a_file_from_a_merge_conflict_is_reviewed() {
    let fixture = Fixture::new();
    fixture.answer_with(CHANGES_REVIEWER);
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-m", "Base"]);
    fixture.git(&["branch", "theirs"]);
    fixture.commit_call("ours");
    fixture.git(&["checkout", "theirs"]);
    fixture.commit_call("theirs");
    fixture.git(&["checkout", "-"]);
    assert!(!fixture.try_git(&["merge", "theirs"]).status.success());

    let mut platform = fixture.platform_with_git();
    fixture.open_changes(&mut platform, 1);
    let topics = "mistakes, concurrency, performance, names, structure and idiom";
    let read = |platform: &mut Platform, expected: &str| {
        let (result, _) = report(platform);
        let read = format!("It read {expected}");
        assert!(result.contains(&read), "{read:?} in {result}");
    };
    // What is asked next, after `ask`.
    let asked = |platform: &mut Platform, ask: &dyn Fn(&mut Platform)| {
        let before = fixture.questions();
        ask(platform);
        report(platform);
        let mut questions = fixture.questions();
        questions.retain(|question| !before.contains(question));
        assert_eq!(questions.len(), 1);
        questions.remove(0).1
    };

    let question = asked(&mut platform, &review_changes);
    let both = "## src/main.rs: Conflicted\n\n     1   fn first() {\n       \
                -     let answer = compute_the_answer();\n     2 + <<<<<<< HEAD\n     \
                3 +     let answer = ours();\n     4 + =======\n     \
                5 +     let answer = theirs();\n     6 + >>>>>>> theirs\n     \
                7       report(answer);\n";
    assert!(question.contains(both), "{question}");
    read(
        &mut platform,
        &format!("1 file with 14 lines for {topics}."),
    );

    // It stays unresolved for Git until the user checks it.
    let resolved = TEXT.replace("compute_the_answer", "both");
    fs::write(fixture.main(), &resolved).unwrap();
    settle(
        &mut platform,
        "the review has the resolved text",
        |platform| shown_files(platform)[0].working.as_deref() == Some(&*resolved),
    );
    let lines = "## src/main.rs: Conflicted\n\n     1   fn first() {\n       \
                 -     let answer = ours();\n     2 +     let answer = both();\n";
    let question = asked(&mut platform, &review_changes);
    assert!(question.contains(lines), "{question}");
    read(
        &mut platform,
        &format!("1 file with 10 lines for {topics}."),
    );
    assert!(report(&mut platform).1);
    let again = |platform: &mut Platform| send(platform, PaneEvent::ReviewAgain);
    let question = asked(&mut platform, &again);
    assert!(question.contains(lines), "{question}");
    read(
        &mut platform,
        &format!("1 file with 10 lines for {topics}."),
    );

    fs::write(fixture.root.join("src/new.rs"), "// One\n// Two\n").unwrap();
    fs::write(fixture.root.join("logo.png"), b"PNG\0").unwrap();
    settle(&mut platform, "the other files are shown", |platform| {
        changed_files(platform) == 3
    });
    asked(&mut platform, &review_changes);
    let expected =
        format!("2 files with 12 lines for {topics}. Left out: logo.png (Binary file). That");
    read(&mut platform, &expected);
}

/// The review looks for what the user chose, knows what the tools report, and says what
/// it read and what it kept back.
#[test]
fn a_review_looks_for_what_the_user_chose() {
    let fixture = Fixture::new();
    fixture.answer_with(THOROUGH);
    let mut platform = fixture.platform();
    let args = serde_json::json!({ "directory": fixture.root });
    let project = CommandId::literal(retrowork_projects::COMMAND_OPEN);
    platform.execute(&project, Some(&args)).unwrap();
    let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
    settle(&mut platform, "the project is open", |_| {
        workspace.project().is_some()
    });
    open(&mut platform, &fixture.main());
    let place = |line| Location {
        file: fixture.main(),
        line,
        column: 1,
    };
    let unused = Diagnostic {
        severity: Severity::Warning,
        message: "unused variable: `question`\nmore".into(),
        location: Some(place(7)),
        end: None,
        details: DiagnosticDetails {
            code: Some("unused_variables".into()),
            ..DiagnosticDetails::default()
        }
        .into(),
    };
    workspace.set_background_problems(&fixture.root, "Clippy", vec![unused]);

    open_dialog(&mut platform);
    choices(&mut platform);
    let switched = |platform: &Platform| {
        let fields = dialog(platform).unwrap().fields;
        let FieldValue::AnyOf(topics) = &fields[0].value else {
            panic!("topics to switch")
        };
        let on = topics.iter().filter(|(_, on)| *on);
        on.map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let change = |platform: &mut Platform, field: &str, input| {
        in_dialog(platform, ViewEvent::FieldChanged(field.into(), input)).unwrap();
    };
    let first = "Mistakes Concurrency Performance Names Structure Idiom";
    assert_eq!(switched(&platform), first);
    // Without anything to look for there is no review.
    for index in 0..6 {
        change(&mut platform, "topics", FieldInput::Option(index));
    }
    let hint = "Switch on a topic, or say what to look for";
    assert_eq!(dialog(&platform).unwrap().summary, hint);
    assert!(in_dialog(&mut platform, ViewEvent::RowActivate(0)).is_err());
    change(&mut platform, "topics", FieldInput::Option(3));
    let wish = "magic numbers";
    change(&mut platform, "wish", FieldInput::Text(wish.into()));
    in_dialog(&mut platform, ViewEvent::RowActivate(0)).unwrap();
    let read = "It read 1 file with 9 lines for names and “magic numbers”";
    let result = format!("Claude (sonnet) has 20 remarks on src/main.rs. {read}");
    assert_eq!(report(&mut platform), (result, false));
    assert!((cards(&platform).iter()).all(|card| card.topic == Some(Topic::Naming)));
    let (_, question) = &fixture.questions()[0];
    let known =
        "\nsrc/main.rs:7: warning [unused_variables]: unused variable: `question` (Clippy)\n";
    assert!(question.contains(known), "{question}");
    let arguments = fixture.arguments();
    for part in [
        "\n- naming: a name or a comment that",
        "\n- requested: what the programmer asks for in their own words: magic numbers\n",
        "at most 20 remarks on each file, the most important ones first",
        r#""enum":["naming","requested"]"#,
    ] {
        assert!(arguments.contains(part), "{part:?} in {arguments}");
    }
    assert!(!arguments.contains("- structure:"), "{arguments}");

    // The next review is told of the remarks, and one click makes it forget them.
    let again = |platform: &mut Platform| {
        open_dialog(platform);
        choices(platform);
        in_dialog(platform, ViewEvent::RowActivate(0)).unwrap();
        report(platform)
    };
    let result = format!(
        "Claude (sonnet) found nothing new in src/main.rs beside 20 earlier remarks. {read}"
    );
    assert_eq!(again(&mut platform), (result, true));
    send(&mut platform, PaneEvent::ReviewAgain);
    settle(&mut platform, "it is reviewed from scratch", |platform| {
        cards(platform).len() == 40
    });
    assert!(!report(&mut platform).1);

    // The choice is kept for the next session.
    end(platform);
    let mut platform = fixture.platform();
    open(&mut platform, &fixture.main());
    open_dialog(&mut platform);
    choices(&mut platform);
    assert_eq!(switched(&platform), "Names");
    let fields = dialog(&platform).unwrap().fields;
    assert!(matches!(&fields[1].value, FieldValue::Text { text, .. } if text == wish));

    // What is too large is not sent.
    fs::write(fixture.other(), "// Large\n".repeat(40_000)).unwrap();
    let count = fixture.questions().len();
    open(&mut platform, &fixture.other());
    let result = "Nothing of src/other.rs was sent to Claude (sonnet). Left out: 1 file of more \
                  than 300 KB";
    assert_eq!(again(&mut platform), (result.to_owned(), false));
    assert_eq!(fixture.questions().len(), count);
}

/// What the assistant remarks on a line of `main.rs` by itself.
fn remark(platform: &mut Platform, id: DocumentId, line: usize, text: &str) -> ThreadId {
    let comments = platform.services().get::<Comments>().unwrap();
    let remark = Remark {
        by: "Claude (sonnet)".into(),
        text: text.into(),
        critical: false,
        topic: Some(Topic::Idiom),
        unasked: true,
    };
    let session = session(platform, id);
    let (path, code) = (session.path(), session.text());
    let shell = platform.shell();
    (comments.add_remark(&path, &code, line - 1..line, remark, shell)).unwrap();
    platform.pump();
    let is_it = |card: &Card| card.entries[0].text == text;
    let card = cards(platform).into_iter().find(is_it).unwrap();
    assert!(card.unasked && card.unread);
    card.id
}

#[test]
fn what_the_assistant_says_unasked_is_unread_until_it_was_seen() {
    let fixture = Fixture::new();
    let mut platform = fixture.platform();
    let id = open(&mut platform, &fixture.main());
    assert!(execute(&mut platform, COMMAND_SHOW_UNREAD).is_err());
    let first = remark(&mut platform, id, 2, "Shorter.");
    let second = remark(&mut platform, id, 7, "Longer.");
    let comments = platform.services().get::<Comments>().unwrap();
    assert_eq!(comments.unread(), 2);
    execute(&mut platform, COMMAND_SHOW_UNREAD).unwrap();
    assert!(platform.shell().is_view_shown(VIEW_COMMENTS));
    assert_eq!(pane(&platform).scope, Scope::All);
    // To see it twice changes nothing.
    send(&mut platform, PaneEvent::Seen(first.clone()));
    send(&mut platform, PaneEvent::Seen(first.clone()));
    assert_eq!(comments.unread(), 1);
    send(&mut platform, PaneEvent::Dismiss(first));
    let path = fixture.main();
    assert_eq!(comments.dismissed(&path), ["Shorter."]);
    assert!(comments.is_dismissed(&path, 1, Topic::Idiom));
    assert!(!comments.is_dismissed(&path, 1, Topic::Naming));
    assert!(!comments.is_dismissed(&path, 6, Topic::Idiom));
    drop(comments);
    end(platform);

    // All of that is known after a restart.
    let mut platform = fixture.platform();
    open(&mut platform, &path);
    let comments = platform.services().get::<Comments>().unwrap();
    settle(&mut platform, "the comments are found", |_| {
        comments.unasked_on(&path).len() == 1 && comments.is_dismissed(&path, 1, Topic::Idiom)
    });
    assert_eq!(
        (comments.unread(), &comments.unasked_on(&path)[0].id),
        (1, &second)
    );
    assert_eq!(comments.dismissed(&path), ["Shorter."]);
    // Taken up again, it is a comment like others.
    let again = cards_with_resolved(&mut platform).remove(0);
    send(&mut platform, PaneEvent::Resolve(again.id, false));
    assert!(comments.dismissed(&path).is_empty());
    comments.outdate(&second);
    platform.pump();
    assert_eq!(comments.unread(), 0);
    let kept = fixture.threads();
    assert_eq!(kept.len(), 2);
}

/// All cards, also those of settled comments.
fn cards_with_resolved(platform: &mut Platform) -> Vec<Card> {
    send(platform, PaneEvent::ShowResolved(true));
    cards(platform)
}

#[test]
fn one_choice_says_how_far_down_the_list_the_assistant_comments() {
    let fixture = Fixture::new();
    let choose = CommandId::literal(COMMAND_UNASKED);
    let level = |platform: &Platform| {
        let choices = platform.command_choices(&choose).unwrap();
        let selected = choices.into_iter().find(|choice| choice.selected).unwrap();
        (selected.id, selected.unavailable)
    };
    let mut platform = fixture.platform();
    assert_eq!(level(&platform), ("off".into(), None));
    assert_eq!(
        platform.command_description(&choose).unwrap(),
        "Unasked comments: off"
    );
    let args = serde_json::json!({ "level": "idiom" });
    platform.execute(&choose, Some(&args)).unwrap();
    settle(&mut platform, "the setting is read", |platform| {
        level(platform).0 == "idiom"
    });
    // Nobody is there to comment.
    let reason = Some("Choose an assistant in the settings first".to_owned());
    assert_eq!(level(&platform).1, reason);
    let words = platform.command_description(&choose).unwrap();
    assert_eq!(words, "Unasked comments: up to idiom");
    let wrong = serde_json::json!({ "level": "all" });
    assert!(platform.execute(&choose, Some(&wrong)).is_err());
    end(platform);

    // Whoever had comments on critical mistakes keeps them.
    let former = "[suggestions]\ncritical-comments = true\n";
    fs::write(fixture.settings(), former).unwrap();
    let mut platform = fixture.platform();
    assert_eq!(level(&platform).0, "critical-mistakes");
    let args = serde_json::json!({ "level": "off" });
    platform.execute(&choose, Some(&args)).unwrap();
    settle(&mut platform, "the setting is read", |platform| {
        level(platform).0 == "off"
    });
    settle(&mut platform, "the former setting is gone", |_| {
        let settings = fs::read_to_string(fixture.settings()).unwrap();
        !settings.contains("critical-comments") && settings.contains("\"off\"")
    });
}
