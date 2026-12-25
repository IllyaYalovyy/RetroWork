//! The Comments module through the platform's public API, with real files, a
//! real repository and a real folder that keeps the comments.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use retrowork_comments::{
    COMMAND_ADD, COMMAND_COPY, COMMAND_NEXT, COMMAND_PREVIOUS, COMMAND_RESOLVE, CommentsModule,
    ThreadId, VIEW_COMMENTS,
    pane::{Card, Code, PaneEvent, PaneModel, Scope},
};
use retrowork_editor::{COMMAND_SAVE, DOCUMENT_SOURCE, EditorModule};
use retrowork_platform::{
    CommandError, CommandId, DesktopRequest, DocumentId, DocumentKind, FocusTarget, GutterShape,
    NativeValue, Platform, StateStore, TextPoint, ViewContent, ViewEvent, ViewId, ViewTarget,
    document_session::{DocumentSession, LineTint, SourceEvent},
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

    fn main(&self) -> PathBuf {
        self.root.join("src/main.rs")
    }

    fn other(&self) -> PathBuf {
        self.root.join("src/other.rs")
    }

    fn platform(&self) -> Platform {
        let platform = Platform::builder()
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(CommentsModule::with_folder(Some(
                self.state.join("comments"),
            )))
            .state_store(StateStore::new(self.state.join("state.json")))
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
    assert!(try_send(&mut platform, follow("src/lost.rs:1")).is_err());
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
