//! Edits across files, on a computer that can refuse a change or go out at any time.

mod texts;

use std::{
    cell::RefCell,
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use retrowork_host::{
    files::{Access, FileSystem as _, Files, Guarded, Kind, Memory, Open},
    place::Place,
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandId, DocumentId, DocumentObserver,
    Module, ModuleManifest, Platform, PlatformBuilder,
    document_file::SearchFileVersion,
    document_session::DocumentSession,
    workspace_edit::{
        Captured, Change, EditError, FileImage, Finished, How, ScannedFile, Target, WorkspaceEdit,
    },
};
use texts::{Texts, edit, flush, open, output};

const STATE: &str = "/state";
const LIMIT: u64 = 1024 * 1024;
/// How long a test waits for something that comes at once.
const SOON: Duration = Duration::from_secs(20);
const CARRY: &str = "edits.carry";

/// Decides about each change of a file, before it happens.
type Guard = Box<dyn FnMut(&Path) -> io::Result<()> + Send>;

/// A computer with its files. A change that it refuses did not happen, so refusing
/// all of them from one moment on leaves what is there when it goes out.
#[derive(Clone)]
struct Computer {
    memory: Memory,
    guard: Arc<Mutex<Guard>>,
    /// Whether the unsaved texts cannot be written to their file, so that only the
    /// journals of edits have the newest ones.
    has_no_recovery_file: Arc<AtomicBool>,
}

fn refused() -> io::Error {
    io::Error::other("the computer refuses it")
}

impl Computer {
    fn new(memory: Memory) -> Self {
        Self {
            memory,
            guard: Arc::new(Mutex::new(Box::new(|_| Ok(())))),
            has_no_recovery_file: Arc::default(),
        }
    }

    fn with(files: &[(&str, &str)]) -> Self {
        let computer = Self::new(Memory::new());
        for (path, text) in files {
            computer.write(path, text);
        }
        computer.restarted()
    }

    /// The files as RetroWork uses them.
    fn files(&self) -> Files {
        let guard = Arc::clone(&self.guard);
        let has_no_recovery_file = Arc::clone(&self.has_no_recovery_file);
        let guard = move |access, path: &Path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match access {
                Access::Read | Access::Watch => Ok(()),
                _ if has_no_recovery_file.load(Ordering::Relaxed)
                    && name.starts_with("recovery-") =>
                {
                    Err(refused())
                }
                _ => guard.lock().unwrap()(path),
            }
        };
        Arc::new(Guarded::new(Arc::new(self.memory.clone()), guard))
    }

    fn guard(&self, guard: impl FnMut(&Path) -> io::Result<()> + Send + 'static) {
        *self.guard.lock().unwrap() = Box::new(guard);
    }

    /// Changes nothing any more once `is_time` for the path that is about to change.
    fn goes_out_when(&self, mut is_time: impl FnMut(&Path) -> bool + Send + 'static) {
        let mut is_out = false;
        self.guard(move |path| {
            is_out = is_out || is_time(path);
            if is_out { Err(refused()) } else { Ok(()) }
        });
    }

    /// The same files after RetroWork has crashed.
    fn restarted(&self) -> Self {
        self.restarted_with(|_| true)
    }

    /// The same computer after it went out, with what [`Memory::after_crash`] leaves.
    /// The former one works again, so that what still runs on it can end.
    fn restarted_with(&self, survives: fn(Kind) -> bool) -> Self {
        let files = self.memory.after_crash(survives);
        self.guard(|_| Ok(()));
        self.has_no_recovery_file.store(false, Ordering::Relaxed);
        Self::new(files)
    }

    /// Another program writes a file.
    fn write(&self, path: &str, text: &str) {
        let folder = Path::new(path).parent().unwrap();
        self.memory.create_dir_all(folder).unwrap();
        self.memory.write(Path::new(path), text.as_bytes()).unwrap();
    }

    fn read(&self, path: &str) -> String {
        self.memory.read_to_string(Path::new(path)).unwrap()
    }

    fn exists(&self, path: &str) -> bool {
        self.memory.exists(Path::new(path))
    }

    /// Gives a file permission bits and an attribute, which edits have to keep.
    fn mark(&self, path: &str) {
        let file = (self.memory.open_with(Path::new(path), Open::change())).unwrap();
        file.set_mode(0o750).unwrap();
        file.set_attribute(b"user.note", Some(b"kept")).unwrap();
    }

    fn is_marked(&self, path: &Path) -> bool {
        let file = self.memory.open(path).unwrap();
        let note = (b"user.note".to_vec(), b"kept".to_vec());
        file.metadata().unwrap().mode == 0o750 && file.attributes().unwrap() == [note].into()
    }

    /// Everything in a folder: the texts of files, and folders without a text. A
    /// marked file has a star after its text.
    fn tree(&self, folder: &str) -> BTreeMap<String, Option<String>> {
        let mut found = BTreeMap::new();
        let mut folders = vec![PathBuf::from(folder)];
        while let Some(folder) = folders.pop() {
            for entry in self.memory.read_dir(&folder).unwrap() {
                let entry = entry.unwrap();
                let path = folder.join(entry.name);
                let text = if entry.kind == Kind::Folder {
                    folders.push(path.clone());
                    None
                } else {
                    let star = if self.is_marked(&path) { "*" } else { "" };
                    Some(self.memory.read_to_string(&path).unwrap() + star)
                };
                found.insert(path.to_str().unwrap().to_owned(), text);
            }
        }
        found
    }

    /// The names in the folder of the session that `is_wanted`.
    fn state(&self, is_wanted: impl Fn(&str) -> bool) -> Vec<String> {
        let Ok(entries) = self.memory.read_dir(Path::new(STATE)) else {
            return Vec::new();
        };
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().name.into_string().unwrap())
            .filter(|name| is_wanted(name))
            .collect();
        names.sort();
        names
    }

    /// The one path in the project that contains `part`.
    fn path_with(&self, part: &str) -> String {
        let paths = self.tree("/project").into_keys();
        let mut paths = paths.filter(|path| path.contains(part));
        let path = paths.next().unwrap();
        assert_eq!(paths.next(), None);
        path
    }

    fn journals(&self) -> Vec<String> {
        self.state(|name| name.contains("workspace-edit-"))
    }
}

/// Edits to carry out, and what came of them.
#[derive(Default)]
struct Edits {
    next: RefCell<Option<(WorkspaceEdit, How)>>,
    finished: RefCell<Option<Finished>>,
    /// What modules were told about files.
    told: RefCell<Vec<String>>,
}

struct EditsModule(Rc<Edits>);

impl Module for EditsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("edits", "Edits", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.observe_documents(Rc::clone(&self.0) as _);
        let edits = Rc::clone(&self.0);
        cx.command(CommandId::literal(CARRY), "Carry Out", move |cx| {
            let (edit, how) = edits.next.take().unwrap();
            let edits = Rc::clone(&edits);
            edit.carry_out(how, cx, move |finished, _| {
                assert!(edits.finished.replace(Some(finished)).is_none());
            });
            Ok(())
        })
    }
}

impl DocumentObserver for Edits {
    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        let told = format!("moved {} to {}", source.display(), destination.display());
        self.told.borrow_mut().push(told);
    }

    fn files_replaced(&self, files: &[(PathBuf, Arc<str>)], _: &mut CommandContext<'_>) {
        let told = files.iter();
        let told = told.map(|(path, text)| format!("replaced {}: {text}", path.display()));
        self.told.borrow_mut().extend(told);
    }

    fn workspace_files_edited(&self, paths: &[PathBuf], _: &mut CommandContext<'_>) {
        let told = format!("edited {} files", paths.len());
        self.told.borrow_mut().push(told);
    }
}

/// RetroWork while it runs on a computer.
struct Window {
    platform: Platform,
    computer: Computer,
    edits: Rc<Edits>,
}

impl Window {
    fn on(computer: &Computer) -> Self {
        Self::build(computer, |builder| builder.recovery_directory(STATE))
    }

    fn build(computer: &Computer, setup: fn(PlatformBuilder) -> PlatformBuilder) -> Self {
        let files = computer.files();
        let edits = Rc::<Edits>::default();
        let builder = Platform::builder()
            .module(Texts(Files::clone(&files)))
            .module(EditsModule(Rc::clone(&edits)))
            .place(move |works| Place::without_programs(files, works));
        let mut platform = setup(builder).build();
        platform.settle(SOON);
        Self {
            platform,
            computer: computer.clone(),
            edits,
        }
    }

    /// Opens a document, and types this text unless it is empty.
    fn open(&mut self, path: &str, unsaved: &str) -> DocumentId {
        let document = open(&mut self.platform, path);
        if !unsaved.is_empty() {
            edit(&mut self.platform, document, unsaved);
        }
        document
    }

    fn session(&self, document: DocumentId) -> DocumentSession {
        let document = self.platform.shell().document(document).unwrap();
        document.provider.session().unwrap()
    }

    fn text(&self, document: DocumentId) -> String {
        self.session(document).text().to_string()
    }

    /// Closes a document and loses what is unsaved in it.
    fn close(&mut self, document: DocumentId) {
        self.platform.close_document(document);
        let question = self.platform.shell_mut().take_confirmation().unwrap();
        self.platform.answer_confirmation(&question, true);
        assert!(self.platform.shell().document(document).is_none());
    }

    fn target(&self, path: &str) -> Target {
        let captured = Captured::read(&self.computer.files(), path.into(), LIMIT);
        Target::new(self.platform.shell(), captured).unwrap()
    }

    fn write(&self, path: &str, text: &str) -> Change {
        let image = FileImage::new(text.into());
        let target = self.target(path);
        target.change(Some(image), Vec::new(), None).unwrap()
    }

    fn remove(&self, path: &str) -> Change {
        self.target(path).remove(None, "remove".into()).unwrap()
    }

    /// Moves a file, whose text becomes `text`.
    fn moves(&self, from: &str, to: &str, text: &str) -> [Change; 2] {
        let source = self.target(from);
        let image = match source.closed() {
            Some((_, image)) => image.with_text(text.into()),
            None => FileImage::new(text.into()),
        };
        let moved = self.target(to).change(Some(image), Vec::new(), None);
        let removed = source.remove(Some(to.into()), "move".into());
        [removed.unwrap(), moved.unwrap()]
    }

    fn start(&mut self, edit: WorkspaceEdit, how: How) {
        self.edits.next.replace(Some((edit, how)));
        let command = CommandId::literal(CARRY);
        self.platform.execute(&command, None).unwrap();
    }

    fn wait_for<T>(&mut self, mut found: impl FnMut(&mut Self) -> Option<T>) -> T {
        let end = Instant::now() + SOON;
        loop {
            if let Some(found) = found(self) {
                return found;
            }
            assert!(Instant::now() < end, "it did not come");
            if self.platform.pump() == 0 {
                self.platform.wait(Duration::from_millis(1));
            }
        }
    }

    fn end(&mut self) -> Finished {
        self.wait_for(|window| window.edits.finished.take())
    }

    fn carry(&mut self, edit: WorkspaceEdit, how: How) -> Finished {
        self.start(edit, how);
        self.end()
    }

    fn make(&mut self, changes: Vec<Change>) -> Finished {
        self.carry(WorkspaceEdit::new(changes).unwrap(), How::default())
    }

    /// The texts that are only in the window, by their paths.
    fn unsaved(&self) -> BTreeMap<String, String> {
        let documents = self.platform.shell().documents().iter();
        documents
            .filter_map(|document| {
                let session = document.provider.session()?;
                let is_unsaved = session.status().dirty;
                is_unsaved.then(|| (document.resource.clone(), session.text().to_string()))
            })
            .collect()
    }

    /// Restores what the last session has left. Returns the texts.
    fn restore(&mut self) -> BTreeMap<String, String> {
        let offered = self.platform.take_recovery_offer();
        let mut offered = offered.map_or(Vec::new(), |offer| offer.documents);
        offered.sort();
        self.platform.answer_recovery(true);
        let restored = self.unsaved();
        assert_eq!(
            offered,
            restored.keys().cloned().collect::<Vec<_>>(),
            "{:?}",
            output(&self.platform)
        );
        restored
    }

    /// Waits until no journal is left.
    fn forget_journals(&mut self) {
        flush(&self.platform);
        self.wait_for(|window| window.computer.journals().is_empty().then_some(()));
        self.platform.settle(SOON);
    }
}

/// Whether an error says so.
fn has(error: &EditError, text: &str) -> bool {
    error.to_string().contains(text)
}

/// The file that an edit failed at.
fn path_of(result: Result<usize, EditError>) -> String {
    let error = result.unwrap_err().to_string();
    error.split(": ").next().unwrap().to_owned()
}

fn undone() -> How {
    How {
        undo: true,
        ..How::default()
    }
}

fn texts(of: &[(&str, &str)]) -> BTreeMap<String, String> {
    let texts = of.iter();
    texts
        .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
        .collect()
}

/// A tree in which folders are the paths that end in a slash.
fn tree(of: &[(&str, &str)]) -> BTreeMap<String, Option<String>> {
    let entries = of.iter();
    entries
        .map(|(path, text)| match path.strip_suffix('/') {
            Some(folder) => (folder.to_owned(), None),
            None => ((*path).to_owned(), Some((*text).to_owned())),
        })
        .collect()
}

/// A project in the middle of some work, and an edit with everything that edits do.
struct Refactoring {
    computer: Computer,
    window: Window,
}

/// What is on the disk and unsaved.
type Work = (BTreeMap<String, Option<String>>, BTreeMap<String, String>);

impl Refactoring {
    fn begin() -> Self {
        let computer = Computer::with(&[
            ("/project/clean.rs", "clean"),
            ("/project/closed.rs", "closed"),
            ("/project/moved.rs", "moved on disk"),
            ("/project/open.rs", "open on disk"),
            ("/project/parser/tree.rs", "tree"),
            ("/project/removed.rs", "removed"),
        ]);
        for path in computer.tree("/project").keys() {
            if path.ends_with(".rs") {
                computer.mark(path);
            }
        }
        let computer = computer.restarted();
        let mut window = Window::on(&computer);
        window.open("/project/open.rs", "draft of open");
        window.open("/project/clean.rs", "");
        window.open("/project/moved.rs", "draft of moved");
        flush(&window.platform);
        Self { computer, window }
    }

    fn edit(&self) -> WorkspaceEdit {
        let window = &self.window;
        let mut changes = vec![
            window.write("/project/open.rs", "new draft of open"),
            window.write("/project/clean.rs", "new clean"),
            window.write("/project/closed.rs", "new closed"),
            window.remove("/project/removed.rs"),
            window.write("/project/made/new.rs", "new"),
        ];
        for (from, to, text) in [
            (
                "/project/parser/tree.rs",
                "/project/syntax/reader/tree.rs",
                "tree",
            ),
            (
                "/project/moved.rs",
                "/project/syntax/elsewhere.rs",
                "new draft of moved",
            ),
        ] {
            changes.extend(window.moves(from, to, text));
        }
        let folder = ("/project/parser".into(), "/project/syntax/reader".into());
        (WorkspaceEdit::new(changes).unwrap()).moving(vec![folder])
    }

    fn before() -> Work {
        let files = tree(&[
            ("/project/clean.rs", "clean*"),
            ("/project/closed.rs", "closed*"),
            ("/project/moved.rs", "moved on disk*"),
            ("/project/open.rs", "open on disk*"),
            ("/project/parser/", ""),
            ("/project/parser/tree.rs", "tree*"),
            ("/project/removed.rs", "removed*"),
        ]);
        let unsaved = texts(&[
            ("/project/moved.rs", "draft of moved"),
            ("/project/open.rs", "draft of open"),
        ]);
        (files, unsaved)
    }

    fn after() -> Work {
        let files = tree(&[
            ("/project/clean.rs", "clean*"),
            ("/project/closed.rs", "new closed*"),
            ("/project/made/", ""),
            ("/project/made/new.rs", "new"),
            ("/project/open.rs", "open on disk*"),
            ("/project/syntax/", ""),
            ("/project/syntax/elsewhere.rs", "moved on disk*"),
            ("/project/syntax/reader/", ""),
            ("/project/syntax/reader/tree.rs", "tree*"),
        ]);
        let unsaved = texts(&[
            ("/project/clean.rs", "new clean"),
            ("/project/open.rs", "new draft of open"),
            ("/project/syntax/elsewhere.rs", "new draft of moved"),
        ]);
        (files, unsaved)
    }

    fn work(&self) -> Work {
        (self.computer.tree("/project"), self.window.unsaved())
    }
}

/// Counts the changes that `run` makes.
fn changes_of(computer: &Computer, run: impl FnOnce()) -> usize {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    computer.guard(move |_| {
        counter.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    run();
    computer.guard(|_| Ok(()));
    count.load(Ordering::Relaxed)
}

#[test]
fn an_edit_changes_files_and_open_documents_and_its_undo_puts_all_back() {
    let mut work = Refactoring::begin();
    let edit = work.edit();
    assert_eq!((edit.len(), edit.needs_preview()), (7, true));
    let finished = work.window.carry(edit, How::default());
    assert_eq!(finished.result, Ok(7));
    work.window.forget_journals();
    assert_eq!(work.work(), Refactoring::after());
    assert_eq!(
        work.window.edits.told.take(),
        [
            "replaced /project/closed.rs: closed",
            "replaced /project/removed.rs: removed",
            "moved /project/parser to /project/syntax/reader",
            "moved /project/moved.rs to /project/syntax/elsewhere.rs",
            "edited 7 files",
        ]
    );
    let finished = work.window.carry(finished.edit, undone());
    assert_eq!(finished.result, Ok(7));
    work.window.forget_journals();
    assert_eq!(work.work(), Refactoring::before());
    assert_eq!(
        work.window.edits.told.take(),
        [
            "replaced /project/closed.rs: new closed",
            "replaced /project/made/new.rs: new",
            "moved /project/syntax/reader to /project/parser",
            "moved /project/syntax/elsewhere.rs to /project/moved.rs",
            "edited 7 files",
        ]
    );
}

#[test]
fn a_new_file_gets_the_rights_that_any_other_has() {
    let computer = Computer::with(&[("/project/old.rs", "old")]);
    let mut window = Window::on(&computer);
    let change = window.write("/project/new.rs", "new");
    assert_eq!(window.make(vec![change]).result, Ok(1));
    let mode = |path| computer.files().metadata(Path::new(path)).unwrap().mode;
    assert_eq!(mode("/project/new.rs"), mode("/project/old.rs"));
}

/// Has a crash before each change of an edit in turn.
fn crash_everywhere(survives: fn(Kind) -> bool) {
    let (before, after) = (Refactoring::before(), Refactoring::after());
    let mut work = Refactoring::begin();
    let edit = work.edit();
    let computer = work.computer.clone();
    let changes = changes_of(&computer, || {
        assert_eq!(work.window.carry(edit, How::default()).result, Ok(7));
    });
    let mut made = 0;
    for change in 0..=changes {
        let mut work = Refactoring::begin();
        let edit = work.edit();
        let mut left = change;
        work.computer.goes_out_when(move |_| {
            let is_time = left == 0;
            left = left.saturating_sub(1);
            is_time
        });
        work.window.carry(edit, How::default());
        let computer = work.computer.restarted_with(survives);
        drop(work);

        let mut window = Window::on(&computer);
        let is_made = computer
            .tree("/project")
            .contains_key("/project/made/new.rs");
        let expected = if is_made { &after } else { &before };
        made += usize::from(is_made);
        let found = window.restore();
        window.forget_journals();
        assert_eq!(
            &(computer.tree("/project"), found),
            expected,
            "{change} of {changes}"
        );
        assert_eq!(
            computer.state(|_| true).len(),
            2,
            "{change}: {:?}",
            computer.state(|_| true)
        );
        // Nothing of it is told again, and what is unsaved still is.
        let computer = computer.restarted();
        drop(window);
        let mut window = Window::on(&computer);
        assert_eq!(output(&window.platform), Vec::<String>::new());
        assert_eq!(&(computer.tree("/project"), window.restore()), expected);
    }
    assert!(made > 0 && made < changes, "{made} of {changes}");
}

#[test]
fn wherever_an_edit_breaks_off_all_of_it_is_made_or_none() {
    crash_everywhere(|_| true);
}

#[test]
fn an_edit_is_made_or_not_when_only_what_was_synced_survives() {
    crash_everywhere(|_| false);
}

#[test]
fn an_edit_is_made_or_not_when_new_names_survive_without_contents() {
    crash_everywhere(|kind| kind == Kind::Folder);
}

#[test]
fn an_edit_is_made_or_not_when_new_contents_survive_without_names() {
    crash_everywhere(|kind| kind == Kind::File);
}

/// Has an edit break off before each change, and the recovery from that as well.
#[test]
fn an_interrupted_recovery_is_continued() {
    let (before, after) = (Refactoring::before(), Refactoring::after());
    for first in (0..200).step_by(9) {
        let mut work = Refactoring::begin();
        let edit = work.edit();
        work.computer.goes_out_when(after_changes(first));
        work.window.carry(edit, How::default());
        for second in (first % 4..90).step_by(4) {
            let computer = work.computer.restarted();
            computer.goes_out_when(after_changes(second));
            let window = Window::on(&computer);
            let computer = computer.restarted();
            drop(window);

            let mut window = Window::on(&computer);
            let is_made = computer.exists("/project/made/new.rs");
            let expected = if is_made { &after } else { &before };
            let found = window.restore();
            window.forget_journals();
            let found = (computer.tree("/project"), found);
            assert_eq!(&found, expected, "{first}, then {second}");
            let left = computer.state(|_| true);
            assert_eq!(left.len(), 2, "{first}, then {second}: {left:?}");
        }
    }
}

/// Says when so many changes have happened.
fn after_changes(mut count: usize) -> impl FnMut(&Path) -> bool + Send {
    move |_| {
        let is_time = count == 0;
        count = count.saturating_sub(1);
        is_time
    }
}

/// Has the disk refuse each single change of an edit, or of its undo, in turn.
fn refuse_each_change(undo: bool) {
    let (before, after) = (Refactoring::before(), Refactoring::after());
    let (from, to) = if undo {
        (&after, &before)
    } else {
        (&before, &after)
    };
    let how = || How {
        undo,
        ..How::default()
    };
    let mut refusals = 0;
    for change in 0.. {
        let mut work = Refactoring::begin();
        let mut edit = work.edit();
        if undo {
            edit = work.window.carry(edit, How::default()).edit;
            work.window.forget_journals();
        }
        let mut is_time = after_changes(change);
        let was_refused = Arc::new(AtomicBool::new(false));
        let refuse = Arc::clone(&was_refused);
        work.computer.guard(move |path| {
            if !refuse.load(Ordering::Relaxed) && is_time(path) {
                refuse.store(true, Ordering::Relaxed);
                return Err(refused());
            }
            Ok(())
        });
        let mut finished = work.window.carry(edit, how());
        if let Err(error) = &finished.result {
            assert!(has(error, "refuses"), "{change}: {error}");
            assert_eq!(&work.work(), from, "{change}");
            refusals += 1;
            finished = work.window.carry(finished.edit, how());
        }
        assert_eq!(finished.result, Ok(7), "{change}");
        // It may have met the file with the unsaved texts, which is then written again.
        let _ = work.window.platform.persistence().unwrap().flush(SOON);
        flush(&work.window.platform);
        work.window.platform.settle(SOON);
        assert_eq!(work.window.unsaved(), to.1, "{change}");

        let computer = work.computer.restarted();
        drop(work);
        let mut window = Window::on(&computer);
        assert_eq!(&(computer.tree("/project"), window.restore()), to);
        window.forget_journals();
        if !was_refused.load(Ordering::Relaxed) {
            break;
        }
    }
    assert!(refusals > 100, "{refusals}");
}

#[test]
fn an_edit_that_the_disk_refuses_changes_nothing_and_can_be_tried_again() {
    refuse_each_change(false);
}

#[test]
fn an_undo_that_the_disk_refuses_changes_nothing_and_can_be_tried_again() {
    refuse_each_change(true);
}

#[test]
fn files_that_cannot_be_put_back_are_at_the_next_start() {
    let before = Refactoring::before();
    let mut broken = 0;
    for change in (0..160).step_by(3) {
        let mut work = Refactoring::begin();
        let edit = work.edit();
        let mut is_time = after_changes(change);
        let mut left = 0;
        // The device fails for a while, so taking the edit back fails as well.
        work.computer.guard(move |path| {
            if left == 0 && is_time(path) {
                left = 40;
            }
            if left > 1 {
                left -= 1;
                return Err(refused());
            }
            Ok(())
        });
        let finished = work.window.carry(edit, How::default());
        let Err(error) = finished.result else {
            continue;
        };
        if !has(&error, "Cannot restore") {
            continue;
        }
        broken += 1;
        assert!(has(&error, "The next start tries it again"), "{error}");
        assert_eq!(work.window.unsaved(), before.1);
        // Nobody knows what the files are, so the edit is of no use any more.
        let again = work.window.carry(finished.edit, How::default());
        assert!(again.result.is_err());

        let computer = work.computer.restarted();
        drop(work);
        let mut window = Window::on(&computer);
        window.forget_journals();
        assert_eq!(
            (computer.tree("/project"), window.restore()),
            before,
            "{change}"
        );
    }
    assert!(broken > 5, "{broken}");
}

#[test]
fn a_session_that_keeps_no_state_makes_all_of_an_edit_or_none() {
    let computer = Computer::with(&[("/project/a", "a"), ("/project/b", "b")]);
    let before = computer.tree("/project");
    let mut window = Window::build(&computer, |builder| builder);
    let edit = vec![
        window.write("/project/a", "new a"),
        window.write("/project/b", "new b"),
    ];
    computer.guard(|path| {
        let is_refused = path == Path::new("/project/b");
        if is_refused { Err(refused()) } else { Ok(()) }
    });
    let failed = window.make(edit);
    assert_eq!(path_of(failed.result), "/project/b");
    assert_eq!(computer.tree("/project"), before);

    computer.guard(|_| Ok(()));
    let finished = window.carry(failed.edit, How::default());
    assert_eq!(finished.result, Ok(2));
    let after = tree(&[("/project/a", "new a"), ("/project/b", "new b")]);
    assert_eq!(computer.tree("/project"), after);
    let temporary = std::env::temp_dir();
    assert_eq!(computer.tree(temporary.to_str().unwrap()), BTreeMap::new());
}

#[test]
fn a_closed_window_takes_its_edit_back() {
    let mut work = Refactoring::begin();
    let edit = work.edit();
    work.window.start(edit, How::default());
    // All files are written, and nobody says that the edit is final.
    let end = Instant::now() + SOON;
    while !work.computer.exists("/project/syntax/elsewhere.rs") {
        assert!(Instant::now() < end);
        std::thread::yield_now();
    }
    let Refactoring { computer, window } = work;
    assert!(window.edits.finished.take().is_none());
    drop(window);
    while !computer.journals().is_empty() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(computer.tree("/project"), Refactoring::before().0);
}

#[test]
fn an_edit_that_nobody_wants_any_more_is_taken_back() {
    let mut work = Refactoring::begin();
    let edit = work.edit();
    let is_wanted: retrowork_platform::workspace_edit::Check = Box::new(|_| {
        Err(EditError::at(
            Path::new("/project"),
            "the project was closed",
        ))
    });
    let how = How {
        is_wanted: Some(is_wanted),
        ..How::default()
    };
    let finished = work.window.carry(edit, how);
    let error = finished.result.unwrap_err();
    assert_eq!(error.to_string(), "/project: the project was closed");
    assert_eq!(work.work(), Refactoring::before());
    assert_eq!(work.window.edits.told.take(), Vec::<String>::new());
    let finished = work.window.carry(finished.edit, How::default());
    assert_eq!(finished.result, Ok(7));
}

#[test]
fn files_of_a_running_edit_are_not_opened_or_edited_by_another() {
    let mut work = Refactoring::begin();
    let (first, second) = (work.edit(), work.edit());
    work.window.start(first, How::default());
    let shell = work.window.platform.shell_mut();
    shell.open_document(texts::KIND.parse().unwrap(), "/project/closed.rs");
    let error = work.window.platform.flush_requests().unwrap_err();
    assert!(
        error.to_string().contains("Cannot open /project/closed.rs"),
        "{error}"
    );

    let first = std::mem::take(&mut *work.window.edits.next.borrow_mut());
    assert!(first.is_none());
    work.window.start(second, How::default());
    // It ends at once, and the first one goes on.
    let error = work
        .window
        .edits
        .finished
        .take()
        .unwrap()
        .result
        .unwrap_err();
    assert!(
        has(&error, "reserved") || has(&error, "is running"),
        "{error}"
    );
    assert_eq!(work.window.end().result, Ok(7));
    work.window.open("/project/closed.rs", "");
    assert_eq!(work.window.unsaved(), Refactoring::after().1);
}

#[test]
fn undo_closes_the_documents_of_new_files_unless_they_have_more_text() {
    let computer = Computer::with(&[("/project/a.rs", "a")]);
    let mut window = Window::on(&computer);
    let new = window.write("/project/new.rs", "new");
    let edit = window.make(vec![new]).edit;
    let document = window.open("/project/new.rs", "more");
    let finished = window.carry(edit, undone());
    let error = finished.result.unwrap_err().to_string();
    assert_eq!(error, "/project/new.rs: the document changed");
    assert_eq!(window.text(document), "more");

    edit_text(&mut window, document, "new");
    let finished = window.carry(finished.edit, undone());
    assert_eq!(finished.result, Ok(1));
    assert!(window.platform.shell().document(document).is_none());
    assert!(!computer.exists("/project/new.rs"));
}

fn edit_text(window: &mut Window, document: DocumentId, text: &str) {
    edit(&mut window.platform, document, text);
}

#[test]
fn files_that_other_programs_have_changed_are_refused() {
    let computer = Computer::with(&[("/project/a.rs", "one"), ("/project/deep/x", "")]);
    let mut window = Window::on(&computer);
    let changes = vec![
        window.write("/project/a.rs", "two"),
        window.write("/project/b.rs", "new"),
    ];
    let edit = WorkspaceEdit::new(changes).unwrap();
    // As long as the text that was read, and written so soon that the time may not tell.
    computer.write("/project/a.rs", "old");
    let finished = window.carry(edit, How::default());
    assert_eq!(path_of(finished.result), "/project/a.rs");
    assert_eq!(computer.read("/project/a.rs"), "old");
    assert!(!computer.exists("/project/b.rs"));

    computer.write("/project/a.rs", "one");
    let finished = window.carry(finished.edit, How::default());
    assert_eq!(finished.result, Ok(2));
    // Another file with the same text has its place.
    computer
        .memory
        .remove_file(Path::new("/project/b.rs"))
        .unwrap();
    computer.write("/project/b.rs", "new");
    let finished = window.carry(finished.edit, undone());
    assert_eq!(path_of(finished.result), "/project/b.rs");
    assert_eq!(computer.read("/project/a.rs"), "two");
    assert_eq!(computer.read("/project/b.rs"), "new");

    // A file or a folder has the place of a new file.
    let edit = WorkspaceEdit::new(vec![window.write("/project/deep/c.rs", "planned")]).unwrap();
    computer.write("/project/deep/c.rs", "external");
    let finished = window.carry(edit, How::default());
    assert!(finished.result.is_err());
    assert_eq!(computer.read("/project/deep/c.rs"), "external");
    let (deep, former) = (Path::new("/project/deep"), Path::new("/project/former"));
    computer.memory.rename(deep, former).unwrap();
    computer.memory.create_dir(deep).unwrap();
    let finished = window.carry(finished.edit, How::default());
    let error = finished.result.unwrap_err().to_string();
    assert_eq!(error, "/project/deep/c.rs: its folder was replaced");
}

#[test]
fn a_dependency_that_is_found_after_the_preview_is_not_written() {
    let computer = Computer::with(&[("/checkout/lib.rs", "original")]);
    let mut window = Window::on(&computer);
    let edit = WorkspaceEdit::new(vec![window.write("/checkout/lib.rs", "changed")]).unwrap();
    let sources = [("/checkout".into(), vec!["/project".into()])];
    let shell = window.platform.shell_mut();
    shell.set_dependency_workspaces(sources.into());
    let finished = window.carry(edit, How::default());
    let error = finished.result.unwrap_err();
    assert!(has(&error, "dependency source is read-only"));
    assert_eq!(computer.read("/checkout/lib.rs"), "original");
}

#[test]
fn an_edit_that_could_not_be_taken_back_after_a_crash_does_not_start() {
    let computer = Computer::with(&[("/project/a.rs", "a")]);
    let mut window = Window::on(&computer);
    let changes = (0..1025).map(|number| window.write(&format!("/project/{number}"), ""));
    let changes = changes.collect();
    let error = window.make(changes).result.unwrap_err();
    assert!(has(&error, "too large"), "{error}");
    assert_eq!(computer.tree("/project").len(), 1);

    // Without a folder for journals.
    computer.goes_out_when(|_| true);
    let mut window = Window::on(&computer);
    computer.guard(|_| Ok(()));
    let change = window.write("/project/a.rs", "new");
    let error = window.make(vec![change]).result.unwrap_err();
    assert!(has(&error, "could not be recovered"), "{error}");
    assert_eq!(computer.read("/project/a.rs"), "a");
}

#[test]
fn a_document_that_was_opened_again_gets_the_text_of_its_newest_tab() {
    for is_final in [false, true] {
        let computer = Computer::with(&[
            ("/project/a.rs", "saved"),
            ("/project/b.rs", "b"),
            ("/project/c.rs", "c"),
        ]);
        let mut window = Window::on(&computer);
        let document = window.open("/project/a.rs", "");
        // Many edits of the first tab, so that its text looks newer than it is.
        for number in 0..20 {
            edit_text(&mut window, document, &format!("discarded {number}"));
        }
        flush(&window.platform);
        computer.has_no_recovery_file.store(true, Ordering::Relaxed);
        window.close(document);
        window.open("/project/a.rs", "typed again");
        let changes = vec![
            window.write("/project/a.rs", "changed"),
            window.write("/project/b.rs", "new b"),
            window.write("/project/c.rs", "new c"),
        ];
        if !is_final {
            computer.goes_out_when(|path| path.ends_with("c.rs"));
        }
        assert_eq!(window.make(changes).result.is_ok(), is_final);
        let computer = computer.restarted();
        drop(window);

        let mut window = Window::on(&computer);
        let (text, file) = if is_final {
            ("changed", "new b")
        } else {
            ("typed again", "b")
        };
        assert_eq!(window.restore(), texts(&[("/project/a.rs", text)]));
        assert_eq!(computer.read("/project/b.rs"), file);
    }
}

#[test]
fn a_text_that_was_discarded_is_not_offered_after_an_edit() {
    for is_moved in [false, true] {
        let computer = Computer::with(&[("/project/a.rs", "saved"), ("/project/b.rs", "b")]);
        let mut window = Window::on(&computer);
        let document = window.open("/project/a.rs", "discarded");
        flush(&window.platform);
        computer.has_no_recovery_file.store(true, Ordering::Relaxed);
        window.close(document);
        window.open("/project/a.rs", "");
        if is_moved {
            let changes = window.moves("/project/a.rs", "/project/moved.rs", "saved");
            assert_eq!(window.make(changes.into()).result, Ok(1));
        } else {
            let changes = vec![
                window.write("/project/a.rs", "changed"),
                window.write("/project/b.rs", "new b"),
            ];
            computer.goes_out_when(|path| path.ends_with("committed.json"));
            assert!(window.make(changes).result.is_err());
        }
        let computer = computer.restarted();
        drop(window);
        if is_moved {
            assert_eq!(computer.read("/project/moved.rs"), "saved");
            computer.write("/project/a.rs", "another file");
        }
        for _ in 0..2 {
            let mut window = Window::on(&computer);
            assert_eq!(window.restore(), texts(&[]));
            assert_eq!(computer.read("/project/b.rs"), "b");
            window.forget_journals();
        }
    }
}

/// Makes two edits of a document whose texts only their journals have.
fn after_two_edits(second: impl Fn(&Window) -> Vec<Change>) -> Computer {
    let computer = Computer::with(&[("/project/a.rs", "saved"), ("/project/b.rs", "b")]);
    let mut window = Window::on(&computer);
    window.open("/project/a.rs", "");
    computer.has_no_recovery_file.store(true, Ordering::Relaxed);
    let first = vec![
        window.write("/project/a.rs", "first"),
        window.write("/project/b.rs", "first b"),
    ];
    assert!(window.make(first).result.is_ok());
    let second = second(&window);
    assert!(window.make(second).result.is_ok());
    assert_eq!(computer.journals().len(), 2);
    computer.restarted()
}

#[test]
fn only_the_newest_text_of_a_document_is_offered_after_several_edits() {
    let computer = after_two_edits(|window| {
        vec![
            window.write("/project/a.rs", "second"),
            window.write("/project/b.rs", "second b"),
        ]
    });
    let mut window = Window::on(&computer);
    assert_eq!(computer.read("/project/b.rs"), "second b");
    assert_eq!(window.restore(), texts(&[("/project/a.rs", "second")]));
    window.forget_journals();
}

#[test]
fn a_text_follows_its_document_to_another_path_and_not_to_a_new_file_at_the_old_one() {
    let computer = after_two_edits(|window| {
        window
            .moves("/project/a.rs", "/project/moved.rs", "first")
            .into()
    });
    computer.write("/project/a.rs", "another file");
    let mut window = Window::on(&computer);
    assert_eq!(window.restore(), texts(&[("/project/moved.rs", "first")]));
    assert_eq!(computer.read("/project/a.rs"), "another file");
    assert_eq!(computer.read("/project/moved.rs"), "saved");
}

#[test]
fn the_text_of_a_removed_file_can_be_saved_to_a_new_one() {
    let computer = after_two_edits(|window| vec![window.remove("/project/a.rs")]);
    computer.write("/project/a.rs", "another file");
    let mut window = Window::on(&computer);
    let offer = window.platform.take_recovery_offer().unwrap().documents;
    assert_eq!(offer.len(), 1);
    assert!(offer[0].starts_with("retrowork:detached:"), "{offer:?}");
    assert!(offer[0].ends_with("/project/a.rs"), "{offer:?}");
    window.platform.answer_recovery(true);
    let [refused] = &window.platform.refused_drafts()[..] else {
        panic!("its file is gone");
    };
    assert_eq!(refused.resource, offer[0]);
    window
        .platform
        .save_draft_copy(refused.id, "/project/a.rs".into());
    window.platform.settle(SOON);
    assert_eq!(computer.read("/project/a.rs"), "another file");
    let id = window.platform.refused_drafts()[0].id;
    window
        .platform
        .save_draft_copy(id, "/project/copy.rs".into());
    window.platform.settle(SOON);
    assert_eq!(computer.read("/project/copy.rs"), "first");
    assert_eq!(window.platform.refused_drafts().len(), 0);
}

/// The older of two tabs gets the path that the newer one has left.
#[test]
fn a_path_belongs_to_the_document_that_got_it_last() {
    for is_removed in [false, true] {
        for has_another_edit in [false, true] {
            let computer = Computer::with(&[
                ("/project/older.rs", "saved"),
                ("/project/path.rs", "former"),
                ("/project/b.rs", "b"),
            ]);
            let mut window = Window::on(&computer);
            window.open("/project/older.rs", "text of the older tab");
            window.open("/project/path.rs", "");
            computer.has_no_recovery_file.store(true, Ordering::Relaxed);
            let changes = if is_removed {
                vec![window.remove("/project/path.rs")]
            } else {
                let away = window.moves("/project/path.rs", "/project/away.rs", "former");
                away.into()
            };
            assert!(window.make(changes).result.is_ok());
            let text = "text of the older tab";
            let there = window.moves("/project/older.rs", "/project/path.rs", text);
            assert!(window.make(there.into()).result.is_ok());
            if has_another_edit {
                let changes = vec![
                    window.write("/project/path.rs", "changed"),
                    window.write("/project/b.rs", "new b"),
                ];
                computer.goes_out_when(|path| path.ends_with("committed.json"));
                assert!(window.make(changes).result.is_err());
            }
            let computer = computer.restarted();
            drop(window);

            let mut window = Window::on(&computer);
            let offer = window.platform.take_recovery_offer().unwrap().documents;
            assert_eq!(offer.len(), 1 + usize::from(is_removed), "{offer:?}");
            window.platform.answer_recovery(true);
            assert_eq!(window.unsaved(), texts(&[("/project/path.rs", text)]));
            let refused = window.platform.refused_drafts();
            assert_eq!(refused.len(), usize::from(is_removed));
            assert_eq!(computer.read("/project/path.rs"), "saved");
            assert_eq!(computer.read("/project/b.rs"), "b");
        }
    }
}

#[test]
fn a_text_that_was_saved_after_an_edit_is_not_offered_again() {
    let computer = Computer::with(&[("/project/a.rs", "saved"), ("/project/b.rs", "b")]);
    let mut window = Window::on(&computer);
    let document = window.open("/project/a.rs", "");
    computer.guard(|path| match path.to_string_lossy().contains(".retired-") {
        true => Err(refused()),
        false => Ok(()),
    });
    let changes = vec![
        window.write("/project/a.rs", "changed"),
        window.write("/project/b.rs", "new b"),
    ];
    assert!(window.make(changes).result.is_ok());
    flush(&window.platform);
    window.wait_for(|window| {
        let lines = output(&window.platform);
        lines
            .iter()
            .any(|line| line.contains("which is needed no more"))
            .then_some(())
    });
    let save = window.session(document).save().unwrap();
    let written = save.request().write(&computer.files());
    save.finish(written);
    edit_text(&mut window, document, "changed");
    flush(&window.platform);
    assert_eq!(computer.journals().len(), 1);
    let computer = computer.restarted();
    drop(window);

    for _ in 0..2 {
        let mut window = Window::on(&computer);
        assert_eq!(window.restore(), texts(&[]));
        assert_eq!(computer.read("/project/a.rs"), "changed");
        assert_eq!(output(&window.platform), Vec::<String>::new());
        window.forget_journals();
    }
}

#[test]
fn edits_wait_for_their_unsaved_texts_only() {
    let computer = Computer::with(&[("/project/a.rs", "saved"), ("/project/b.rs", "b")]);
    let mut window = Window::on(&computer);
    window.open("/project/a.rs", "");
    computer.has_no_recovery_file.store(true, Ordering::Relaxed);
    for number in 0..12 {
        let change = window.write("/project/b.rs", &number.to_string());
        assert_eq!(window.make(vec![change]).result, Ok(1));
        assert_eq!(computer.journals().len(), 0);
    }
    let both = |window: &mut Window, text: &str| {
        let changes = vec![
            window.write("/project/a.rs", text),
            window.write("/project/b.rs", text),
        ];
        window.make(changes).result
    };
    for number in 0..8 {
        assert_eq!(both(&mut window, &number.to_string()), Ok(2));
    }
    assert_eq!(computer.journals().len(), 8);
    let error = both(&mut window, "one too many").unwrap_err();
    assert!(has(&error, "too many earlier edits"), "{error}");
    assert_eq!(computer.read("/project/b.rs"), "7");

    computer
        .has_no_recovery_file
        .store(false, Ordering::Relaxed);
    window.forget_journals();
    assert_eq!(both(&mut window, "again"), Ok(2));
}

/// Leaves the journal of an edit that removes `a.rs` and changes `b.rs`.
fn interrupted(when: impl Fn(&Path) -> bool + Send + 'static) -> Computer {
    let computer = Computer::with(&[("/project/a.rs", "original"), ("/project/b.rs", "b")]);
    let mut window = Window::on(&computer);
    let changes = vec![
        window.remove("/project/a.rs"),
        window.write("/project/b.rs", "new b"),
    ];
    computer.goes_out_when(when);
    window.make(changes);
    computer.restarted()
}

#[test]
fn a_file_that_changes_while_it_is_removed_goes_back_to_its_place() {
    let computer = Computer::with(&[("/project/a.rs", "original"), ("/project/b.rs", "b")]);
    let mut window = Window::on(&computer);
    let changes = vec![
        window.remove("/project/a.rs"),
        window.write("/project/b.rs", "new b"),
    ];
    let program = computer.clone();
    let mut has_written = false;
    computer.guard(move |path| {
        // It was checked already, and moves away now.
        if path.ends_with("a.rs") && !std::mem::replace(&mut has_written, true) {
            program.write("/project/a.rs", "external");
        }
        Ok(())
    });
    let error = window.make(changes).result.unwrap_err();
    assert!(has(&error, "/project/a.rs stays as it is"), "{error}");
    let expected = [("/project/a.rs", "external"), ("/project/b.rs", "b")];
    assert_eq!(computer.tree("/project"), tree(&expected));
}

#[test]
fn a_program_that_writes_the_same_text_during_an_edit_is_no_conflict() {
    let computer = Computer::with(&[("/project/a.rs", "a"), ("/project/b.rs", "b")]);
    let mut window = Window::on(&computer);
    let changes = vec![
        window.write("/project/a.rs", "new a"),
        window.write("/project/b.rs", "new b"),
    ];
    let program = computer.clone();
    computer.guard(move |path| {
        if path.ends_with("b.rs") {
            let first = Path::new("/project/a.rs");
            program.memory.remove_file(first).unwrap();
            program.write("/project/a.rs", "new a");
        }
        Ok(())
    });
    let finished = window.make(changes);
    assert_eq!(finished.result, Ok(2));
    computer.guard(|_| Ok(()));
    assert_eq!(window.carry(finished.edit, undone()).result, Ok(2));
    let expected = [("/project/a.rs", "a"), ("/project/b.rs", "b")];
    assert_eq!(computer.tree("/project"), tree(&expected));
}

#[test]
fn a_program_that_still_writes_to_a_removed_file_does_not_lose_that() {
    let expect_told = |computer: &Computer, parts: &[&str]| {
        let window = Window::on(computer);
        let told = output(&window.platform).join("\n");
        let journal = computer.journals().pop().unwrap();
        let originals = format!("{STATE}/{journal}/originals.json");
        assert!(computer.read(&originals).contains("original"));
        for part in [parts, &[&originals]].concat() {
            assert!(told.contains(part), "{told}");
        }
        drop(window);
        let window = Window::on(computer);
        assert_eq!(output(&window.platform), Vec::<String>::new());
    };
    for is_final in [false, true] {
        let was_final = Mutex::new(false);
        let computer = interrupted(move |path| {
            let mut was_final = was_final.lock().unwrap();
            let is_time = !is_final || *was_final;
            *was_final |= path.ends_with("committed.json");
            is_time && *was_final
        });
        let removed = computer.path_with("/removed-");
        assert_eq!(computer.read(&removed), "original");
        computer.write(&removed, "external");
        if is_final {
            expect_told(
                &computer,
                &["removed by an edit and then changed", &removed],
            );
            assert!(!computer.exists("/project/a.rs"));
            assert_eq!(computer.read(&removed), "external");
            assert_eq!(computer.read("/project/b.rs"), "new b");
            continue;
        }
        // Its place is free, unless there is a new file.
        let taken = computer.restarted();
        expect_told(&computer, &["/project/a.rs stays as it is"]);
        let expected = [("/project/a.rs", "external"), ("/project/b.rs", "b")];
        assert_eq!(computer.tree("/project"), tree(&expected));
        taken.write("/project/a.rs", "another");
        expect_told(&taken, &["removed by an edit and then changed", &removed]);
        assert_eq!(taken.read("/project/a.rs"), "another");
        assert_eq!(taken.read(&removed), "external");
        assert_eq!(taken.read("/project/b.rs"), "b");
    }
}

#[test]
fn a_file_that_somebody_else_removed_is_not_made_again() {
    // The computer goes out right before the file moves away.
    let computer = interrupted(|path| path.ends_with("a.rs"));
    let file = Path::new("/project/a.rs");
    computer.memory.remove_file(file).unwrap();
    let window = Window::on(&computer);
    let told = output(&window.platform).join("\n");
    assert!(told.contains("/project/a.rs stays as it is"), "{told}");
    assert!(!computer.exists("/project/a.rs"));
}

#[test]
fn a_file_that_cannot_be_restored_is_tried_again_and_a_changed_one_is_left_alone() {
    let computer = interrupted(|path| path.ends_with("committed.json"));
    computer.write("/project/b.rs", "newer");
    computer.guard(|path| match path.ends_with("a.rs") {
        true => Err(refused()),
        false => Ok(()),
    });
    let window = Window::on(&computer);
    let told = output(&window.platform);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[0].contains("/project/b.rs stays as it is"), "{told:?}");
    assert!(told[1].contains("Cannot restore /project/a.rs"), "{told:?}");
    drop(window);

    computer.guard(|_| Ok(()));
    let window = Window::on(&computer);
    assert_eq!(
        output(&window.platform),
        ["Took back an edit that was interrupted"]
    );
    assert_eq!(computer.read("/project/a.rs"), "original");
    assert_eq!(computer.read("/project/b.rs"), "newer");
    drop(window);
    let window = Window::on(&computer);
    assert_eq!(output(&window.platform), Vec::<String>::new());
    // The text that was not restored is kept for the user.
    assert_eq!(computer.journals().len(), 1);
}

#[test]
fn a_journal_that_cannot_be_trusted_changes_nothing() {
    let left = interrupted(|path| path.ends_with("committed.json"));
    let journal = format!("{STATE}/{}", left.journals()[0]);
    let damaged = |damage: &dyn Fn(&Computer)| {
        let computer = left.restarted();
        damage(&computer);
        let window = Window::on(&computer);
        let told = output(&window.platform).join("\n");
        assert!(
            told.contains("Cannot recover the interrupted edit"),
            "{told}"
        );
        assert!(!computer.exists("/project/a.rs"));
        assert_eq!(computer.read("/project/b.rs"), "new b");
        assert_eq!(computer.journals().len(), 1);
        told
    };
    let originals = format!("{journal}/originals.json");
    let told = damaged(&|computer| computer.write(&originals, "{ truncated"));
    assert!(told.contains("cannot read originals.json"), "{told}");
    let progress = format!("{journal}/progress.json");
    let told = damaged(&|computer| computer.write(&progress, "{ truncated"));
    assert!(told.contains("cannot read progress.json"), "{told}");
    let told = damaged(&|computer| {
        computer
            .memory
            .set_mode(Path::new(&journal), 0o755)
            .unwrap()
    });
    assert!(told.contains("others have access"), "{told}");

    let computer = left.restarted();
    drop(Window::on(&computer));
    assert_eq!(computer.read("/project/a.rs"), "original");
}

/// Plans replacing the text of a file that a search has read. An open document gives
/// its own text.
fn scanned(window: &Window, path: &str, document: Option<DocumentId>) -> Change {
    let (shell, files) = (window.platform.shell(), window.computer.files());
    let file = Path::new(path);
    let target = if let Some(document) = document {
        let session = window.session(document);
        let version = SearchFileVersion::capture(&files, file).unwrap();
        let expected = (document, session.revision(), session.baseline());
        Target::scanned_session(shell, path.into(), LIMIT, expected, version)
    } else {
        let scanned = ScannedFile::read(&files, file, LIMIT).unwrap();
        assert_eq!(&*scanned.text(), "old");
        Target::scanned_file(shell, &scanned, LIMIT)
    };
    let image = FileImage::new("new".into());
    (target.unwrap().change(Some(image), Vec::new(), None)).unwrap()
}

#[test]
fn a_replacement_goes_on_without_the_files_that_cannot_change() {
    let names = ["changed", "closed", "edited", "open", "saved", "soon_open"];
    let paths = names.map(|name| format!("/project/{name}.rs"));
    let files: Vec<_> = paths.iter().map(|path| (path.as_str(), "old")).collect();
    let computer = Computer::with(&files);
    let mut window = Window::on(&computer);
    let is_open = |path: &str| {
        ["edited", "/open.", "saved"]
            .iter()
            .any(|name| path.contains(name))
    };
    let documents: BTreeMap<_, _> = (paths.iter().filter(|path| is_open(path)))
        .map(|path| (path.clone(), window.open(path, "")))
        .collect();
    let changes = paths.iter().map(|path| {
        let document = documents.get(path).copied();
        scanned(&window, path, document)
    });
    let edit = WorkspaceEdit::new(changes.collect()).unwrap();
    // Four files are not any more what the search has seen.
    computer.write(&paths[0], "changed");
    edit_text(&mut window, documents[&paths[2]], "typed");
    computer.write(&paths[4], "saved by another program");
    window.open(&paths[5], "");
    flush(&window.platform);
    computer.has_no_recovery_file.store(true, Ordering::Relaxed);

    let how = How {
        leaves_out: true,
        ..How::default()
    };
    let finished = window.carry(edit, how);
    assert_eq!(finished.result, Ok(2), "{:?}", finished.skipped);
    let mut skipped: Vec<_> = finished.skipped.iter().map(ToString::to_string).collect();
    skipped.sort();
    for (skipped, index) in skipped.iter().zip([0, 2, 4, 5]) {
        assert!(skipped.starts_with(&paths[index]), "{skipped}");
    }
    assert_eq!(skipped.len(), 4, "{skipped:?}");
    let left = |computer: &Computer| paths.clone().map(|path| computer.read(&path));
    let made = [
        "changed",
        "new",
        "old",
        "old",
        "saved by another program",
        "old",
    ];
    assert_eq!(left(&computer), made);
    let unsaved = [(paths[2].as_str(), "typed"), (paths[3].as_str(), "new")];
    assert_eq!(window.unsaved(), texts(&unsaved));

    // The journal has nothing about the document that was left out.
    let computer = computer.restarted();
    let finished = window.carry(finished.edit, undone());
    assert_eq!(finished.result, Ok(2));
    assert_eq!(window.unsaved(), texts(&unsaved[..1]));
    let mut window = Window::on(&computer);
    assert_eq!(window.restore(), texts(&unsaved));
    assert_eq!(left(&computer), made);
}
