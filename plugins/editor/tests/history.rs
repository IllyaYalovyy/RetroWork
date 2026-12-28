//! Back and Forward through the places navigation left, through the platform's
//! public API. The tests stand in for the front end: they report each cursor
//! that a document asks to show.

use std::{
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use retrowork_editor::{
    COMMAND_BACK, COMMAND_FORWARD, DOCUMENT_SOURCE, EditorModule, MENU_GO, open_source,
    open_source_file, reveal_source,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, DocumentFactory,
    DocumentId, DocumentKind, MenuId, Module, ModuleManifest, OpenRequest, OpenedDocument,
    Platform, Shell, TextModel, TextPoint, ViewContent, ViewEvent, ViewProvider, ViewTarget,
};

/// A kind of document that is not a source, such as a file search.
const OTHER: &str = "test.other";

struct Other;

impl ViewProvider for Other {
    fn content(&self, _shell: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
}

impl DocumentFactory for Other {
    fn open(
        &self,
        _request: &OpenRequest<'_>,
        _cx: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        Ok(OpenedDocument {
            title: "Other".into(),
            provider: Rc::new(Other),
        })
    }
}

struct OtherModule;

impl Module for OtherModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.other", "Other", "1.0.0".parse().unwrap())
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.document_factory(DocumentKind::literal(OTHER), Rc::new(Other))
    }
}

struct App {
    platform: Platform,
    directory: tempfile::TempDir,
}

impl App {
    /// An editor with `a.src`, `b.src` and `c.src`, each of 100 lines.
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let text: String = (1..=100).map(|line| format!("line {line}\n")).collect();
        for name in ["a.src", "b.src", "c.src"] {
            fs::write(directory.path().join(name), &text).unwrap();
        }
        let platform = (Platform::builder())
            .module(EditorModule)
            .module(OtherModule)
            .build();
        Self {
            platform,
            directory,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().canonicalize().unwrap().join(name)
    }

    fn execute(&mut self, id: &str) -> Result<(), String> {
        (self.platform.execute(&CommandId::new(id).unwrap(), None))
            .map_err(|error| error.to_string())
    }

    /// Ends the turn: carries out queued requests, waits for the active
    /// source to load and shows the cursor it asks for.
    fn turn(&mut self) {
        self.platform.flush_requests().unwrap();
        self.show();
    }

    fn show(&mut self) {
        let Some(document) = self.platform.shell().active_document() else {
            return;
        };
        if document.kind.as_str() != DOCUMENT_SOURCE {
            return;
        }
        let id = document.id;
        let deadline = Instant::now() + Duration::from_secs(20);
        while self
            .platform
            .shell()
            .document(id)
            .unwrap()
            .provider
            .loaded()
            != Some(Ok(()))
        {
            assert!(Instant::now() < deadline, "the source did not load");
            self.platform.wait(Duration::from_millis(20));
            self.platform.pump();
            // Reading the content installs a finished load.
            self.platform.document_content(id);
        }
        let Some(ViewContent::Source(model)) = self.platform.document_content(id) else {
            panic!("source")
        };
        if let Some(reveal) = model.reveal {
            self.move_cursor(reveal.point.line, reveal.point.column);
        } else if self.platform.shell().cursor(id).is_none() {
            self.move_cursor(1, 1);
        }
    }

    /// The user moves the cursor of the active document.
    fn move_cursor(&mut self, line: usize, column: usize) {
        let id = self.active();
        let point = TextPoint::new(line, column);
        self.platform.shell_mut().set_cursor(id, point);
        // Moving by hand replaces what the last reveal asked for.
        self.platform
            .view_event(&ViewTarget::Document(id), ViewEvent::Reveal(point))
            .unwrap();
    }

    fn jump(&mut self, name: &str, line: usize) {
        let path = self.path(name);
        open_source(self.platform.shell_mut(), &path, TextPoint::new(line, 1));
        self.turn();
    }

    fn active(&self) -> DocumentId {
        self.platform.shell().active_document().unwrap().id
    }

    /// The active file and cursor line, such as `a.src:7`.
    fn place(&self) -> String {
        let document = self.platform.shell().active_document().unwrap();
        let name = Path::new(&document.resource).file_name().unwrap();
        let point = self.platform.shell().cursor(document.id).unwrap();
        format!("{}:{}", name.to_string_lossy(), point.line)
    }

    fn back(&mut self) -> String {
        self.walk(COMMAND_BACK)
    }

    fn forward(&mut self) -> String {
        self.walk(COMMAND_FORWARD)
    }

    /// Goes to another place, whose file is looked at first.
    fn walk(&mut self, command: &str) -> String {
        self.execute(command).unwrap();
        self.platform.settle(Duration::from_secs(20));
        self.turn();
        self.place()
    }

    fn unavailable(&self, id: &str) -> Option<String> {
        self.platform
            .command_disabled_reason(&CommandId::new(id).unwrap(), None)
    }

    fn close_active(&mut self) {
        let id = self.active();
        self.platform.close_document(id);
        assert!(self.platform.shell().document(id).is_none());
        self.show();
    }

    fn output(&self) -> String {
        let lines = self.platform.shell().output().lines();
        lines
            .iter()
            .map(|line| format!("{}\n", line.text))
            .collect()
    }
}

#[test]
fn the_go_menu_starts_with_back_and_forward() {
    let app = App::new();
    let contributions = app.platform.contributions();
    let items: Vec<_> = (contributions.menu_items(&MenuId::literal(MENU_GO)))
        .iter()
        .take(2)
        .map(|item| (item.title.clone(), item.command.to_string()))
        .collect();
    assert_eq!(
        items,
        [
            ("Back".to_owned(), COMMAND_BACK.to_owned()),
            ("Forward".to_owned(), COMMAND_FORWARD.to_owned())
        ]
    );
    let key = |command| {
        let chord = contributions.chord_for(&CommandId::literal(command), None);
        chord.expect("a shortcut").as_str()
    };
    assert_eq!(
        [key(COMMAND_BACK), key(COMMAND_FORWARD)],
        ["alt-left", "alt-right"]
    );
}

#[test]
fn back_and_forward_walk_the_places_that_jumps_to_other_files_left() {
    let mut app = App::new();
    assert_eq!(
        app.unavailable(COMMAND_BACK).as_deref(),
        Some("No earlier location")
    );
    app.jump("a.src", 1);
    app.move_cursor(7, 3);
    app.turn();
    app.jump("b.src", 20);
    app.move_cursor(22, 1);
    app.jump("c.src", 30);
    assert_eq!(
        app.unavailable(COMMAND_FORWARD).as_deref(),
        Some("No later location")
    );

    assert_eq!(app.back(), "b.src:22");
    assert_eq!(app.back(), "a.src:7");
    let id = app.active();
    assert_eq!(app.platform.shell().cursor(id).unwrap().column, 3);
    assert!(app.unavailable(COMMAND_BACK).is_some());
    assert_eq!(app.forward(), "b.src:22");
    assert_eq!(app.forward(), "c.src:30");
    assert!(app.unavailable(COMMAND_FORWARD).is_some());
}

#[test]
fn only_distant_jumps_within_a_file_are_recorded_and_a_new_jump_drops_the_way_forward() {
    let mut app = App::new();
    app.jump("a.src", 1);
    app.move_cursor(5, 1);
    app.jump("a.src", 15);
    assert!(
        app.unavailable(COMMAND_BACK).is_some(),
        "ten lines are nearby"
    );
    app.jump("a.src", 26);
    assert_eq!(app.back(), "a.src:15");
    assert!(app.unavailable(COMMAND_FORWARD).is_none());
    app.jump("a.src", 80);
    assert!(app.unavailable(COMMAND_FORWARD).is_some());
    assert_eq!(app.back(), "a.src:15");
}

#[test]
fn the_oldest_places_are_forgotten_beyond_the_limit() {
    let mut app = App::new();
    app.jump("a.src", 1);
    for step in 0..60 {
        app.jump(if step % 2 == 0 { "b.src" } else { "a.src" }, step + 1);
    }
    let mut steps = 0;
    while app.unavailable(COMMAND_BACK).is_none() {
        app.back();
        steps += 1;
        assert!(steps <= 60, "the history does not end");
    }
    assert_eq!(steps, 50);
    // The ten oldest are gone: the earliest left is where the eleventh jump
    // started.
    assert_eq!(app.place(), "a.src:10");
}

/// Jumps from `a.src:10` to `b.src:20` to `c.src:30`, then closes `b.src`.
fn three_files_with_the_middle_one_closed() -> App {
    let mut app = App::new();
    app.jump("a.src", 10);
    app.jump("b.src", 20);
    let b = app.active();
    app.jump("c.src", 30);
    app.platform.close_document(b);
    app
}

impl App {
    fn is_open(&self, name: &str) -> bool {
        let path = self.path(name).display().to_string();
        let documents = self.platform.shell().documents();
        documents.iter().any(|document| document.resource == path)
    }
}

#[test]
fn a_closed_file_is_reopened() {
    let mut app = three_files_with_the_middle_one_closed();
    assert!(!app.is_open("b.src"));
    assert_eq!(app.back(), "b.src:20");
    assert!(app.is_open("b.src"));
    assert_eq!(app.back(), "a.src:10");
    app.close_active();
    // The file used before is in front again, and Forward goes on from there.
    assert_eq!(app.place(), "b.src:20");
    assert_eq!(app.forward(), "c.src:30");
}

#[test]
fn steps_that_are_asked_for_at_once_follow_each_other() {
    let mut app = three_files_with_the_middle_one_closed();
    app.execute(COMMAND_BACK).unwrap();
    app.execute(COMMAND_BACK).unwrap();
    app.platform.settle(Duration::from_secs(20));
    app.turn();
    assert_eq!(app.place(), "a.src:10");
    assert_eq!(app.forward(), "b.src:20");
    assert_eq!(app.forward(), "c.src:30");
}

#[test]
fn a_closed_file_that_moved_is_opened_from_its_new_path() {
    let mut app = three_files_with_the_middle_one_closed();
    let (old, new) = (app.path("b.src"), app.path("moved.src"));
    fs::rename(&old, &new).unwrap();
    app.platform.shell_mut().files_moved(vec![(old, new)]);
    app.turn();
    assert_eq!(app.back(), "moved.src:20");
}

#[test]
fn a_file_that_is_gone_is_skipped_with_a_message() {
    let mut app = three_files_with_the_middle_one_closed();
    fs::remove_file(app.path("b.src")).unwrap();
    assert_eq!(app.back(), "a.src:10");
    let message = app.platform.shell().status().to_owned();
    assert!(message.starts_with("Skipped "), "{message}");
    assert!(message.contains("b.src:20:1"), "{message}");
    assert!(message.contains("no longer exists"), "{message}");
    assert!(app.output().contains(&message), "{}", app.output());
    assert!(!app.is_open("b.src"));
}

#[test]
fn when_every_place_is_gone_the_cursor_stays() {
    let mut app = App::new();
    app.jump("a.src", 10);
    app.jump("b.src", 20);
    let a = app.platform.shell().documents()[0].id;
    app.platform.close_document(a);
    fs::remove_file(app.path("a.src")).unwrap();
    assert_eq!(app.back(), "b.src:20");
    assert!(app.platform.shell().status().contains("a.src:10:1"));
    assert!(app.unavailable(COMMAND_BACK).is_some());
    assert!(
        app.unavailable(COMMAND_FORWARD).is_some(),
        "staying leaves no way forward"
    );
}

#[test]
fn a_removed_file_is_skipped_even_while_its_tab_is_open() {
    let mut app = App::new();
    app.jump("a.src", 40);
    app.jump("b.src", 2);
    fs::remove_file(app.path("a.src")).unwrap();
    assert_eq!(app.back(), "b.src:2");
    let message = app.platform.shell().status().to_owned();
    assert!(message.starts_with("Skipped "), "{message}");
    assert!(message.contains("a.src:40:1"), "{message}");
    assert!(message.contains("no longer exists"), "{message}");
    assert!(app.output().contains(&message), "{}", app.output());
    assert!(app.is_open("a.src"), "the tab keeps its text");
    assert!(app.unavailable(COMMAND_BACK).is_some());
}

#[test]
fn a_jump_from_another_kind_of_document_leaves_the_last_source() {
    let mut app = App::new();
    app.jump("a.src", 30);
    let other = DocumentKind::literal(OTHER);
    app.platform.shell_mut().open_document(other, "search");
    app.turn();
    app.jump("b.src", 5);
    assert_eq!(app.back(), "a.src:30");
}

#[test]
fn a_jump_whose_place_is_not_known_yet_records_the_departure_once() {
    let mut app = App::new();
    app.jump("a.src", 30);
    let b = app.path("b.src");
    open_source_file(app.platform.shell_mut(), &b);
    app.turn();
    reveal_source(app.platform.shell_mut(), &b, TextPoint::new(70, 1));
    app.turn();
    assert_eq!(app.place(), "b.src:70");
    assert_eq!(app.back(), "a.src:30");
    assert!(app.unavailable(COMMAND_BACK).is_some());

    // Opening the file already in front moves nothing, so nothing is left.
    let a = app.path("a.src");
    open_source_file(app.platform.shell_mut(), &a);
    app.turn();
    assert!(app.unavailable(COMMAND_BACK).is_some());
}

#[test]
fn nothing_is_recorded_before_a_source_has_shown_its_cursor() {
    let mut app = App::new();
    app.jump("a.src", 1);
    let path = app.path("b.src");
    // Both requests run before the front end ever draws b.src.
    open_source(app.platform.shell_mut(), &path, TextPoint::new(9, 1));
    app.platform.flush_requests().unwrap();
    let c = app.path("c.src");
    open_source(app.platform.shell_mut(), &c, TextPoint::new(9, 1));
    app.turn();
    assert_eq!(app.back(), "a.src:1");
    assert!(app.unavailable(COMMAND_BACK).is_some());
}
