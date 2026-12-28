//! The Local History module through the platform's public API, with real files and a
//! real folder that keeps their texts.

use std::{
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_editor::{COMMAND_SAVE, DOCUMENT_SOURCE, EditorModule};
use retrowork_host::files::{Access, Guarded};
use retrowork_local_history::{
    COMMAND_NEWER, COMMAND_OLDER, COMMAND_RESTORE, COMMAND_SHOW, DOCUMENT_HISTORY,
    LocalHistoryModule,
};
use retrowork_platform::{
    CommandId, DocumentId, DocumentKind, Platform, ViewContent, ViewTarget,
    document_session::{DocumentSession, SourceEvent},
    review::{ReviewEvent, ReviewModel},
};
use retrowork_projects::ProjectsModule;

/// A file, and a folder that keeps its texts.
struct Fixture {
    folder: tempfile::TempDir,
    file: PathBuf,
    files: Guarded,
    platform: Platform,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().canonicalize().unwrap().join("notes.txt");
        fs::write(&file, "one\n").unwrap();
        let files = Guarded::disk();
        let platform = platform(folder.path(), &files);
        Self {
            folder,
            file,
            files,
            platform,
        }
    }

    fn execute(&mut self, command: &str) {
        let command = CommandId::new(command).unwrap();
        self.platform.execute(&command, None).unwrap();
    }

    /// Runs inbox completions until `condition` holds.
    fn settle(&mut self, what: &str, condition: impl Fn(&Platform) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !condition(&self.platform) {
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            self.platform.wait(Duration::from_millis(20));
            self.platform.pump();
        }
    }

    fn open(&mut self) -> DocumentId {
        let kind = DocumentKind::literal(DOCUMENT_SOURCE);
        let path = self.file.to_str().unwrap();
        self.platform.shell_mut().open_document(kind, path);
        self.platform.flush_requests().unwrap();
        let id = self.platform.shell().active_document().unwrap().id;
        self.settle("the file is open", |platform| {
            session(platform, id).is_some()
        });
        // A document follows its file from the first time it is drawn.
        self.platform.document_content(id);
        id
    }

    /// Types `text` instead of what the open file has, and saves it.
    fn save(&mut self, id: DocumentId, text: &str) {
        let event = SourceEvent::Edited(text.into()).into();
        let target = ViewTarget::Document(id);
        self.platform.view_event(&target, event).unwrap();
        self.execute(COMMAND_SAVE);
        self.settle("the file is saved", |platform| {
            !session(platform, id).unwrap().status().dirty
        });
        // The end of the turn that saved it.
        self.platform.flush_requests().unwrap();
    }

    /// Ends the application, which waits for what is still to be written, and starts
    /// it again.
    fn restart(&mut self) {
        let shutdown = self.platform.begin_shutdown().unwrap();
        shutdown.shutdown(Duration::from_secs(20)).unwrap();
        self.platform = platform(self.folder.path(), &self.files);
    }

    /// Shows the history of the file in front once it has `count` versions.
    fn show(&mut self, count: usize) -> Rc<ReviewModel> {
        self.execute(COMMAND_SHOW);
        self.settle("the versions are read", |platform| {
            shown(platform).is_some_and(|model| model.bases.len() == count)
        });
        shown(&self.platform).unwrap()
    }

    fn send(&mut self, event: ReviewEvent) {
        let id = history(&self.platform).unwrap();
        let target = ViewTarget::Document(id);
        self.platform.view_event(&target, event.into()).unwrap();
    }
}

fn platform(folder: &Path, files: &Guarded) -> Platform {
    let history = LocalHistoryModule::with_folder(Some(folder.join("history")));
    let platform = Platform::builder()
        .user_settings(folder.join("settings.toml"))
        .files(Arc::new(files.clone()))
        .module(EditorModule)
        .module(ProjectsModule::default())
        .module(history)
        .build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform
}

fn session(platform: &Platform, id: DocumentId) -> Option<DocumentSession> {
    platform.shell().document(id)?.provider.session()
}

fn history(platform: &Platform) -> Option<DocumentId> {
    let documents = platform.shell().documents().iter();
    let mut histories = documents.filter(|it| it.kind.as_str() == DOCUMENT_HISTORY);
    histories.next().map(|history| history.id)
}

fn shown(platform: &Platform) -> Option<Rc<ReviewModel>> {
    match platform.document_content(history(platform)?)? {
        ViewContent::Review(model) => Some(model),
        _ => None,
    }
}

/// The text that the file is compared with.
fn base(platform: &Platform) -> String {
    let model = shown(platform).unwrap();
    model.files[0].base.as_deref().unwrap().to_owned()
}

#[test]
fn a_saved_file_can_have_an_earlier_text_again() {
    let mut fixture = Fixture::new();
    let file = fixture.open();
    fixture.save(file, "one\ntwo\n");
    fixture.save(file, "one\n2\nthree\n");
    // What it had before the first save, and what each save wrote.
    let model = fixture.show(3);
    let details: Vec<_> = model
        .bases
        .iter()
        .map(|base| base.detail.as_str())
        .collect();
    assert_eq!(details, ["+2 −1", "+1 −0", "The oldest one"]);
    assert!(model.bases[2].label.starts_with("Before "));
    assert_eq!(base(&fixture.platform), "one\ntwo\n");

    fixture.execute(COMMAND_OLDER);
    assert_eq!(base(&fixture.platform), "one\n");
    fixture.execute(COMMAND_NEWER);
    let oldest = model.bases[2].id.clone();
    fixture.send(ReviewEvent::Compare(oldest));
    fixture.execute(COMMAND_RESTORE);
    let session = session(&fixture.platform, file).unwrap();
    assert_eq!(session.text(), "one\n");
    assert!(session.status().dirty, "the user decides whether it stays");
    let restore = CommandId::literal(COMMAND_RESTORE);
    let refusal = fixture.platform.command_disabled_reason(&restore, None);
    assert_eq!(refusal.as_deref(), Some("The file has this text"));

    // A save that closes the file counts as well.
    fixture.platform.close_document(file);
    let question = fixture.platform.shell_mut().take_confirmation().unwrap();
    fixture.platform.save_and_close(&question);
    fixture.settle("the file is closed", |platform| {
        platform.shell().document(file).is_none()
    });
    fixture.show(4);
}

#[test]
fn texts_that_something_else_replaces_are_kept() {
    let mut fixture = Fixture::new();
    let id = fixture.open();
    let written = fixture.file.with_file_name("written.txt");
    fs::write(&written, "other program\n").unwrap();
    fs::rename(&written, &fixture.file).unwrap();
    fixture.settle("the file is read again", |platform| {
        session(platform, id).unwrap().text() == "other program\n"
    });
    fixture.show(2);

    let moved = fixture.file.with_file_name("moved.txt");
    let shell = fixture.platform.shell_mut();
    shell.files_replaced(vec![(moved.clone(), "closed\n".into())]);
    shell.files_moved(vec![(moved, fixture.file.clone())]);
    fixture.platform.flush_requests().unwrap();
    fixture.show(3);

    // The next start still knows them.
    fixture.restart();
    fixture.open();
    let model = fixture.show(3);
    assert_eq!(model.bases[0].label.split(' ').next(), Some("Before"));

    // The user can want to have none.
    let folder = fixture.folder.path().to_owned();
    fs::write(folder.join("settings.toml"), "[local-history]\ndays = 0\n").unwrap();
    fixture.restart();
    let file = fixture.open();
    fixture.save(file, "secret\n");
    fixture.restart();
    let history = fs::read_dir(folder.join("history")).unwrap();
    assert_eq!(history.count(), 0);
}

#[test]
fn the_user_hears_of_texts_that_cannot_be_kept() {
    const PROBLEM: &str = "Local History: the disk is full";
    let full = || io::Error::other("the disk is full");
    let mut fixture = Fixture::new();
    let id = fixture.open();
    fixture.save(id, "two\n");
    fixture.show(2);
    fixture.open();

    let history = fixture.folder.path().join("history");
    let is_kept = move |access, path: &Path| access == Access::Change && path.starts_with(&history);
    let refused = is_kept.clone();
    fixture
        .files
        .set_guard(move |access, path| match refused(access, path) {
            true => Err(full()),
            false => Ok(()),
        });
    fixture.save(id, "three\n");
    fixture.settle("the problem is told", |platform| {
        let lines = platform.shell().output().lines();
        lines.iter().any(|line| line.text == PROBLEM)
    });

    // The last one fails after the window has closed.
    let paused = fixture.files.pause(is_kept);
    fixture.save(id, "four\n");
    paused.wait(Duration::from_secs(20));
    let shutdown = fixture.platform.begin_shutdown().unwrap();
    paused.fail(full());
    let ended = shutdown.shutdown(Duration::from_secs(20));
    assert_eq!(ended, Err(PROBLEM.into()));
}

#[test]
fn a_file_without_a_text_says_why_it_is_not_compared() {
    let mut fixture = Fixture::new();
    let id = fixture.open();
    fixture.save(id, "two\n");
    fixture.show(2);
    fixture.platform.close_document(id);
    let name = fixture.file.display().to_string();
    let hint = |platform: &Platform| shown(platform).unwrap().empty_hint.clone();

    fs::remove_file(&fixture.file).unwrap();
    fixture.execute(COMMAND_SHOW);
    fixture.settle("the file is missed", |platform| {
        hint(platform) == format!("{name} is no longer there")
    });
    fs::write(&fixture.file, [0xff]).unwrap();
    fixture.execute(COMMAND_SHOW);
    fixture.settle("the file has no text", |platform| {
        hint(platform).starts_with(&format!("{name} cannot be read: "))
    });
}
