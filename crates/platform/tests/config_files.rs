//! Configuration files that a module follows, through the public API.

use std::{
    cell::{Cell, RefCell},
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use retrowork_host::{
    Connection, Route,
    files::{Access, Guarded},
    line::Line,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandDefinition, CommandId, Module, ModuleManifest,
    Platform, config_files::ConfigFiles,
};
use semver::Version;
use serde_json::json;

/// Has the files read again, twice, and keeps then what the window knows of one.
const LOOK: &str = "test.look";

/// Follows the files that a test names.
struct Follower;

#[derive(Default)]
struct Followed {
    files: Rc<ConfigFiles>,
    /// How many times another text was told that the window did not make.
    changes: Rc<Cell<usize>>,
    /// What the window knew after [`LOOK`].
    known: Rc<RefCell<Option<Result<String, String>>>>,
}

impl Module for Follower {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.follower", "Follower", Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let followed = Followed::default();
        let changes = Rc::clone(&followed.changes);
        (followed.files).start(&cx.host(), move |_| changes.set(changes.get() + 1));
        let (files, known) = (Rc::clone(&followed.files), Rc::clone(&followed.known));
        let look = CommandDefinition::new(CommandId::literal(LOOK), "Look", move |cx| {
            let file = PathBuf::from(cx.string_arg("file")?);
            files.look();
            files.look();
            let (looked, known) = (Rc::clone(&files), Rc::clone(&known));
            files.when_looked(cx, move |_| *known.borrow_mut() = looked.text(&file));
            Ok(())
        });
        cx.register_command(look)?;
        cx.provide(Rc::new(followed))
    }
}

struct Fixture {
    folder: tempfile::TempDir,
    disk: Guarded,
    platform: Platform,
    followed: Rc<Followed>,
}

impl Fixture {
    /// Follows a file with this text.
    fn new(text: &str) -> (Self, PathBuf) {
        Self::on(Guarded::disk(), text)
    }

    fn on(disk: Guarded, text: &str) -> (Self, PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let platform = Platform::builder()
            .files(Arc::new(disk.clone()))
            .module(Follower)
            .build();
        let followed = platform.services().get::<Followed>().unwrap();
        let file = folder.path().canonicalize().unwrap().join("one.toml");
        fs::write(&file, text).unwrap();
        followed.files.follow(&file, Some(text.into()));
        let fixture = Self {
            folder,
            disk,
            platform,
            followed,
        };
        (fixture, file)
    }

    fn text(&self, file: &Path) -> Option<String> {
        self.followed.files.text(file).transpose().unwrap()
    }

    #[track_caller]
    fn wait_until(&mut self, what: &str, is_true: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !is_true(self) {
            assert!(Instant::now() < end, "{what}");
            self.platform.wait(Duration::from_millis(5));
            self.platform.pump();
        }
    }
}

/// Puts `add` after what the file has.
fn append(add: &'static str) -> impl Fn(Option<&str>) -> Result<String, String> {
    move |text| Ok(format!("{}{add}", text.unwrap_or_default()))
}

#[test]
fn a_file_is_followed_from_when_the_window_has_read_it() {
    let (mut fixture, file) = Fixture::new("a");
    assert_eq!(fixture.text(&file).as_deref(), Some("a"));
    // The file is never empty meanwhile, which would be a change, too.
    let other = file.with_file_name("other");
    fs::write(&other, "b").unwrap();
    fs::rename(other, &file).unwrap();
    fixture.wait_until("the other text is told", |fixture| {
        fixture.text(&file).as_deref() == Some("b")
    });
    assert_eq!(fixture.followed.changes.get(), 1);
    fs::remove_file(&file).unwrap();
    fixture.wait_until("the end of the file is told", |fixture| {
        fixture.text(&file).is_none()
    });
}

#[test]
fn a_file_that_the_system_does_not_watch_is_followed_too() {
    let disk = Guarded::disk();
    disk.set_guard(|access, _| match access {
        Access::Watch => Err(io::Error::other("no watch is left")),
        _ => Ok(()),
    });
    let (mut fixture, file) = Fixture::on(disk, "a");
    for text in ["b", "c"] {
        fs::write(&file, text).unwrap();
        fixture.wait_until("the other text is told", |fixture| {
            fixture.text(&file).as_deref() == Some(text)
        });
    }
}

#[test]
fn a_change_from_before_the_file_was_followed_is_told() {
    let (mut fixture, _) = Fixture::new("");
    let file = fixture.folder.path().canonicalize().unwrap().join("two");
    fs::write(&file, "new").unwrap();
    fixture.followed.files.follow(&file, Some("old".into()));
    assert_eq!(fixture.text(&file).as_deref(), Some("old"));
    fixture.wait_until("the new text is told", |fixture| {
        fixture.text(&file).as_deref() == Some("new")
    });
}

#[test]
fn a_forgotten_file_gets_what_the_window_has_changed_and_is_followed_no_more() {
    let (mut fixture, file) = Fixture::new("a");
    let other = file.with_file_name("other.toml");
    fs::write(&other, "").unwrap();
    fixture.followed.files.follow(&other, Some(String::new()));

    let paused = fixture.disk.pause({
        let folder = file.parent().unwrap().to_owned();
        move |access, path| access == Access::Change && path.starts_with(&folder)
    });
    let files = Rc::clone(&fixture.followed.files);
    files.change(&file, append("b")).unwrap();
    paused.wait(Duration::from_secs(5));
    // This one waits for the first, which is on its way to the disk.
    files.change(&file, append("c")).unwrap();
    assert_eq!(fixture.text(&file).as_deref(), Some("abc"));
    files.forget(&file);
    assert_eq!(files.text(&file), None);
    drop(paused);

    // The files are written in the order of the changes.
    files.change(&other, append("d")).unwrap();
    fixture.wait_until("the other file is written", |_| {
        fs::read_to_string(&other).unwrap() == "d"
    });
    assert_eq!(fs::read_to_string(&file).unwrap(), "abc");
    fs::write(&file, "e").unwrap();
    fs::write(&other, "f").unwrap();
    fixture.wait_until("the other text is told", |fixture| {
        fixture.text(&other).as_deref() == Some("f")
    });
    assert_eq!(files.text(&file), None);
}

#[test]
fn a_change_of_a_forgotten_file_that_another_program_changed_is_told() {
    let (mut fixture, file) = Fixture::new("a");
    fs::write(&file, "b").unwrap();
    fixture.followed.files.change(&file, append("+")).unwrap();
    fixture.followed.files.forget(&file);
    fixture.wait_until("the lost change is told", |fixture| {
        let status = fixture.platform.shell().status();
        status.contains("Cannot change") && status.ends_with("another program has just changed it")
    });
    assert_eq!(fs::read_to_string(&file).unwrap(), "b");
}

#[test]
fn a_window_without_a_connection_tells_when_a_change_is_lost() {
    let lost = "The last changes of settings can be lost: the connection is lost: it is closed";
    for (is_changed, expected) in [(false, Ok(())), (true, Err(lost.to_owned()))] {
        let line = Line::default();
        let connection = Connection::new(line.clone(), line.clone()).unwrap();
        let platform = Platform::builder()
            .module(Follower)
            .project("elsewhere", Route::Helper(connection))
            .build();
        let files = Rc::clone(&platform.services().get::<Followed>().unwrap().files);
        files.follow(Path::new("/one.toml"), Some("a".into()));
        if is_changed {
            files.change(Path::new("/one.toml"), append("b")).unwrap();
        }
        files.stop();
        let shutdown = platform.begin_shutdown().unwrap();
        line.break_off("it is closed");
        assert_eq!(shutdown.shutdown(Duration::from_secs(10)), expected);
    }
}

#[test]
fn a_look_tells_first_what_was_written_before_it() {
    let (mut fixture, file) = Fixture::new("a");
    let files = Rc::clone(&fixture.followed.files);
    assert!(!files.is_looking());
    fs::write(&file, "b").unwrap();
    let args = json!({ "file": file });
    let look = CommandId::literal(LOOK);
    fixture.platform.execute(&look, Some(&args)).unwrap();
    assert!(files.is_looking() && fixture.followed.known.borrow().is_none());
    fixture.wait_until("both looks have ended", |_| !files.is_looking());
    assert_eq!(*fixture.followed.known.borrow(), Some(Ok("b".into())));

    // Without anybody to look, the window goes on with what it knows.
    files.stop();
    fs::write(&file, "c").unwrap();
    fixture.followed.known.take();
    fixture.platform.execute(&look, Some(&args)).unwrap();
    assert_eq!(*fixture.followed.known.borrow(), Some(Ok("b".into())));
}

#[test]
fn changes_that_cannot_be_written_are_taken_back() {
    let (mut fixture, file) = Fixture::new("a");
    let files = Rc::clone(&fixture.followed.files);
    fixture.disk.set_guard(|access, _| match access {
        Access::Change => Err(io::Error::other("the disk is full")),
        _ => Ok(()),
    });
    let back = Rc::new(RefCell::new(Vec::new()));
    for add in ["b", "c"] {
        let back = Rc::clone(&back);
        files
            .change_or(&file, append(add), move |_| back.borrow_mut().push(add))
            .unwrap();
    }
    assert_eq!(fixture.text(&file).as_deref(), Some("abc"));
    fixture.wait_until("the changes are taken back", |_| back.borrow().len() == 2);
    // Each one can bring back what was before it.
    assert_eq!(*back.borrow(), ["c", "b"]);
    assert_eq!(fixture.text(&file).as_deref(), Some("a"));
    let message = fixture.platform.shell().status();
    assert!(message.contains("the disk is full"), "{message}");
}

#[test]
fn a_change_that_the_new_text_does_not_allow_is_taken_back() {
    let (mut fixture, file) = Fixture::new("a");
    let files = Rc::clone(&fixture.followed.files);
    let is_back = Rc::new(Cell::new(false));
    let paused = fixture.disk.pause({
        let folder = file.parent().unwrap().to_owned();
        move |access, path| access == Access::Change && path.starts_with(&folder)
    });
    let only_a = |text: Option<&str>| match text {
        Some("a") => Ok("a, changed".into()),
        _ => Err("it has no a".into()),
    };
    files
        .change_or(&file, only_a, {
            let is_back = Rc::clone(&is_back);
            move |_| is_back.set(true)
        })
        .unwrap();
    paused.wait(Duration::from_secs(5));
    // Another program is faster.
    fs::write(&file, "b").unwrap();
    drop(paused);
    fixture.wait_until("the change is taken back", |_| is_back.get());
    assert_eq!(fixture.text(&file).as_deref(), Some("b"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "b");
}
