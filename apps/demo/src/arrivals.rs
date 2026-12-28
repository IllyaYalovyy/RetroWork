//! Files and folders that the program was started with.
//!
//! Every state folder has one window. Its process holds a lock in the folder and
//! listens on a socket there. A later start gives it what is to be opened, and
//! ends.

use std::{
    cell::RefCell,
    collections::VecDeque,
    fs::{self, File, Permissions, TryLockError},
    io::{self, BufRead as _, BufReader, Read as _, Write as _},
    os::unix::{
        fs::PermissionsExt as _,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, Dependency, DesktopRequest,
    DocumentObserver, Module, ModuleManifest, Platform, TextPoint, Tone, places::name_and_place,
    services::Inbox,
};
use retrowork_projects::ProjectWorkspace;
use semver::Version;
use serde::{Deserialize, Serialize};

const LOCK: &str = "window.lock";
const SOCKET: &str = "window.sock";
const DONE: &[u8] = b"done\n";
/// How long a start waits for an answer of the window that is open.
const PATIENCE: Duration = Duration::from_secs(10);
/// The most bytes that a start may send.
const MOST_BYTES: u64 = 1024 * 1024;

/// A folder, or a file and maybe a place in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// The absolute path of something that exists.
    pub path: PathBuf,
    /// Where to go in the file.
    pub point: Option<TextPoint>,
    /// Whether it is a folder.
    pub is_folder: bool,
}

#[expect(clippy::disallowed_methods, reason = "there is no window yet")]
impl Place {
    /// Reads a word of the command line, such as `src/main.rs:12:5`.
    pub fn read(word: &str) -> Result<Self, String> {
        let find = |name: &str| fs::canonicalize(name).ok();
        // The name of a file can end like a place, too.
        let found = find(word).map(|path| (path, None)).or_else(|| {
            let (name, point) = name_and_place(word);
            Some((find(name).filter(|path| path.is_file())?, point))
        });
        let (path, point) = found.ok_or_else(|| format!("there is no file or folder `{word}`"))?;
        Ok(Self {
            is_folder: path.is_dir(),
            path,
            point,
        })
    }
}

/// What a start of the program found.
pub enum Start {
    /// No other window uses the state folder.
    First(Window),
    /// The window that uses it was given what is to be opened.
    GivenAway,
}

/// The lock of the state folder and the socket for later starts, or why this
/// window goes without them.
#[expect(clippy::disallowed_types, reason = "a lock is held by a real file")]
pub struct Window(io::Result<(File, UnixListener)>);

/// Makes this process the one that shows the window of the state folder `state`,
/// or gives `places` to the window that is open. It fails if that one does not
/// answer.
#[expect(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "there is no window yet"
)]
pub fn start(state: &Path, places: &[Place]) -> io::Result<Start> {
    let socket = state.join(SOCKET);
    let deadline = Instant::now() + PATIENCE;
    let lock = fs::create_dir_all(state).and_then(|()| {
        let mut lock = File::options();
        lock.create(true)
            .write(true)
            .truncate(false)
            .open(state.join(LOCK))
    });
    let first = |channel| Ok(Start::First(Window(channel)));
    let lock = match lock {
        Ok(lock) => lock,
        Err(error) => return first(Err(error)),
    };
    loop {
        match lock.try_lock() {
            Ok(()) => return first(listen(&socket).map(|listener| (lock, listener))),
            Err(TryLockError::Error(error)) => return first(Err(error)),
            Err(TryLockError::WouldBlock) => {}
        }
        // The other process may be about to show its window or to end.
        match give(&socket, places, deadline) {
            Ok(()) => return Ok(Start::GivenAway),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Makes the socket of the process that has the lock.
#[expect(clippy::disallowed_methods, reason = "there is no window yet")]
fn listen(socket: &Path) -> io::Result<UnixListener> {
    // The process that left this one has ended.
    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn give(socket: &Path, places: &[Place], deadline: Instant) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    let left = deadline.saturating_duration_since(Instant::now());
    stream.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
    let mut request = serde_json::to_vec(places)?;
    request.push(b'\n');
    stream.write_all(&request)?;
    let mut answer = Vec::new();
    stream.take(DONE.len() as u64).read_to_end(&mut answer)?;
    if answer == DONE {
        Ok(())
    } else {
        Err(io::Error::other("the window that is open gives no answer"))
    }
}

impl Window {
    /// Opens in the window of `platform` what later starts give to it.
    pub fn serve(self, platform: &Platform) {
        let (lock, listener) = match self.0 {
            Ok(channel) => channel,
            Err(error) => {
                let message = format!("Later starts of RetroWork cannot use this window: {error}");
                platform.shell().output().append(message, Tone::Warning);
                return;
            }
        };
        let inbox = platform.services().inbox().clone();
        let serve = move || {
            // The process has the lock for as long as it runs.
            let _lock = lock;
            for stream in listener.incoming().flatten() {
                // A start that fails says so itself.
                let _ = receive(stream, &inbox);
            }
        };
        let _ = thread::Builder::new()
            .name("later starts".into())
            .spawn(serve);
    }
}

/// Reads what a start sends and answers once the window has it.
fn receive(mut stream: UnixStream, inbox: &Inbox) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    let mut line = String::new();
    BufReader::new(&stream)
        .take(MOST_BYTES)
        .read_line(&mut line)?;
    let places: Vec<Place> = serde_json::from_str(&line)?;
    let (tell, told) = mpsc::channel();
    let open = Box::new(move |cx: &mut CommandContext<'_>| {
        if let Some(arrivals) = cx.services.get::<Arrivals>() {
            arrivals.open(places, cx);
            cx.shell.ask_desktop(DesktopRequest::Raise);
            let _ = tell.send(());
        }
    });
    if inbox.post_blocking(open).is_ok() && told.recv_timeout(PATIENCE).is_ok() {
        stream.write_all(DONE)?;
    }
    Ok(())
}

/// Opens files and folders from outside in the window.
pub(crate) struct ArrivalsModule(pub(crate) Vec<Place>);

impl Module for ArrivalsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("retrowork.arrivals", "Command Line", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let arrivals = Rc::new(Arrivals {
            workspace: cx.require_service()?,
            folders: RefCell::default(),
        });
        cx.provide(Rc::clone(&arrivals))?;
        cx.observe_documents(arrivals);
        if !self.0.is_empty() {
            // The documents of the last session open first.
            let places = self.0.clone();
            let open = move |cx: &mut CommandContext<'_>| {
                if let Some(arrivals) = cx.services.get::<Arrivals>() {
                    arrivals.open(places, cx);
                }
            };
            let _ = cx.inbox().try_post(Box::new(open));
        }
        Ok(())
    }
}

/// Opens files at once, and folders as soon as it can.
struct Arrivals {
    workspace: Rc<ProjectWorkspace>,
    /// Folders open one after the other, and after those of the last session.
    folders: RefCell<VecDeque<PathBuf>>,
}

impl Arrivals {
    fn open(&self, places: Vec<Place>, cx: &mut CommandContext<'_>) {
        for Place {
            path,
            point,
            is_folder,
        } in places
        {
            match point {
                _ if is_folder => self.folders.borrow_mut().push_back(path),
                Some(point) => retrowork_editor::open_source(cx.shell, &path, point),
                None => retrowork_editor::open_source_file(cx.shell, &path),
            }
        }
    }
}

impl DocumentObserver for Arrivals {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        while !self.workspace.is_discovering() {
            let Some(folder) = self.folders.borrow_mut().pop_front() else {
                return;
            };
            if let Err(error) = self.workspace.open_folder(folder, cx) {
                cx.shell.report_failure(error.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use retrowork_platform::ViewContent;

    use super::*;

    #[test]
    fn a_word_names_a_file_with_a_place_or_a_folder() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        fs::create_dir(root.join("src")).unwrap();
        for name in ["src/main.rs", "odd:7"] {
            fs::write(root.join(name), "").unwrap();
        }
        let at = |line, column| Some(TextPoint { line, column });
        for (word, path, point) in [
            (".", "", None),
            ("src", "src", None),
            ("src/main.rs", "src/main.rs", None),
            ("src/../src/main.rs:12", "src/main.rs", at(12, 1)),
            ("src/main.rs:12:5", "src/main.rs", at(12, 5)),
            ("odd:7", "odd:7", None),
        ] {
            let path = root.join(path).components().collect();
            let place = Place::read(&root.join(word).display().to_string());
            let is_folder = matches!(word, "." | "src");
            let expected = Place {
                path,
                point,
                is_folder,
            };
            assert_eq!(place, Ok(expected), "{word}");
        }
        for word in ["gone.rs", "gone.rs:3", "src:3"] {
            let word = root.join(word).display().to_string();
            let error = Place::read(&word).unwrap_err();
            assert_eq!(error, format!("there is no file or folder `{word}`"));
        }
    }

    #[test]
    fn a_later_start_opens_its_files_in_the_window_that_is_open() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let (project, state) = (root.join("project"), root.join("state"));
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(root.join("b.txt"), "three\n").unwrap();
        fs::create_dir(&state).unwrap();
        // The socket of a process that was killed.
        drop(UnixListener::bind(state.join(SOCKET)).unwrap());

        let read = |words: &[&str]| -> Vec<Place> {
            let places = words
                .iter()
                .map(|word| root.join(word).display().to_string());
            places.map(|word| Place::read(&word).unwrap()).collect()
        };
        let options = crate::Options {
            open: read(&["b.txt"]),
            ..crate::Options::default()
        };
        let mut platform = crate::build_platform(&options);
        let Start::First(window) = start(&state, &[]).unwrap() else {
            panic!("there is no other window");
        };
        window.serve(&platform);
        let title = |platform: &Platform| Some(platform.shell().active_document()?.title.clone());
        let mut until = |what: &str, is_so: &dyn Fn(&Platform) -> bool| {
            let deadline = Instant::now() + PATIENCE;
            while !is_so(&platform) {
                assert!(Instant::now() < deadline, "{what}");
                platform.wait(Duration::from_millis(20));
                platform.pump();
            }
        };
        until("the first file", &|platform| {
            title(platform).as_deref() == Some("b.txt")
        });

        let places = read(&["project", "project/a.txt:2"]);
        let later = thread::spawn(move || start(&state, &places));
        until("the second file", &|platform| {
            title(platform).as_deref() == Some("a.txt")
        });
        assert!(matches!(later.join().unwrap(), Ok(Start::GivenAway)));
        until("the project", &|platform| {
            let workspace = platform.services().get::<ProjectWorkspace>().unwrap();
            (workspace.project()).is_some_and(|open| open.root == project)
        });
        until("the line", &|platform| {
            let file = platform.shell().active_document().unwrap().id;
            matches!(platform.document_content(file), Some(ViewContent::Source(source))
                if source.reveal.is_some_and(|reveal| reveal.point == TextPoint::new(2, 1)))
        });
    }
}
