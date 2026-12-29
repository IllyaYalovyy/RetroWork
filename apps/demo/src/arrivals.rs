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
    os::{
        fd::AsRawFd as _,
        unix::{
            fs::PermissionsExt as _,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, Dependency, DesktopRequest,
    DocumentObserver, Module, ModuleManifest, Platform, Tone, here,
    places::{FindNamed, Named},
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

/// Something that a start of the program wants to be opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arrival {
    /// On this computer, where it was found.
    Here(Named),
    /// The readings of a word for the computer that has the projects.
    There(Vec<String>),
}

impl Arrival {
    /// Reads a word of the command line, such as `src/main.rs:12:5`.
    #[expect(clippy::disallowed_methods, reason = "there is no window yet")]
    pub fn here(word: &str) -> Result<Self, String> {
        let folder = std::env::current_dir().map_err(|error| error.to_string())?;
        Named::find(here().files(), &folder, word).map(Self::Here)
    }

    /// The shell puts the `home` folder of the user here where they typed `~`, so a path in
    /// it can also mean the same one in their home folder there.
    pub fn there(word: String, home: Option<&Path>) -> Self {
        let below = home.and_then(|home| Path::new(&word).strip_prefix(home).ok());
        let below = below.map(|below| format!("~/{}", below.display()));
        Self::There([word].into_iter().chain(below).collect())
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
/// or gives `arrivals` to the window that is open. It fails if that one does not
/// answer.
#[expect(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "there is no window yet"
)]
pub fn start(state: &Path, arrivals: &[Arrival]) -> io::Result<Start> {
    let deadline = Instant::now() + PATIENCE;
    let opened = fs::create_dir_all(state).and_then(|()| {
        let mut lock = File::options();
        lock.create(true).write(true).truncate(false);
        Ok((lock.open(state.join(LOCK))?, File::open(state)?))
    });
    let first = |channel| Ok(Start::First(Window(channel)));
    let (lock, folder) = match opened {
        Ok(opened) => opened,
        Err(error) => return first(Err(error)),
    };
    // The path of a socket has about a hundred bytes at most. That of the folder can have
    // more, as it names the computer that has the projects.
    let socket = PathBuf::from(format!("/proc/self/fd/{}/{SOCKET}", folder.as_raw_fd()));
    loop {
        match lock.try_lock() {
            Ok(()) => return first(listen(&socket).map(|listener| (lock, listener))),
            Err(TryLockError::Error(error)) => return first(Err(error)),
            Err(TryLockError::WouldBlock) => {}
        }
        // The other process may be about to show its window or to end.
        match give(&socket, arrivals, deadline) {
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

fn give(socket: &Path, arrivals: &[Arrival], deadline: Instant) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    let left = deadline.saturating_duration_since(Instant::now());
    stream.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
    let mut request = serde_json::to_vec(arrivals)?;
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
    let given: Vec<Arrival> = serde_json::from_str(&line)?;
    let (tell, told) = mpsc::channel();
    let open = Box::new(move |cx: &mut CommandContext<'_>| {
        if let Some(arrivals) = cx.services.get::<Arrivals>() {
            arrivals.open(given, cx);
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
pub(crate) struct ArrivalsModule(pub(crate) Vec<Arrival>);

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
            let first = self.0.clone();
            let open = move |cx: &mut CommandContext<'_>| {
                if let Some(arrivals) = cx.services.get::<Arrivals>() {
                    arrivals.open(first, cx);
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
    fn open(&self, arrivals: Vec<Arrival>, cx: &mut CommandContext<'_>) {
        let mut words = Vec::new();
        for arrival in arrivals {
            match arrival {
                Arrival::Here(named) => self.open_named(named, cx),
                Arrival::There(readings) => words.push(readings),
            }
        }
        if words.is_empty() {
            return;
        }
        let open = |found: Vec<Result<Named, String>>, cx: &mut CommandContext<'_>| {
            let arrivals = cx.services.get::<Self>();
            for named in found {
                match (named, &arrivals) {
                    (Ok(named), Some(arrivals)) => arrivals.open_named(named, cx),
                    (Err(reason), _) => cx.shell.report_failure(reason),
                    (Ok(_), None) => {}
                }
            }
        };
        cx.services.host().ask(FindNamed(words), open).detach();
    }

    fn open_named(&self, named: Named, cx: &mut CommandContext<'_>) {
        let Named {
            path,
            point,
            is_folder,
        } = named;
        match point {
            _ if is_folder => self.folders.borrow_mut().push_back(path),
            Some(point) => retrowork_editor::open_source(cx.shell, &path, point),
            None => retrowork_editor::open_source_file(cx.shell, &path),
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
    use retrowork_platform::{TextPoint, ViewContent};

    use super::*;

    #[test]
    fn a_later_start_opens_its_files_in_the_window_that_is_open() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let (project, state) = (root.join("project"), root.join("state".repeat(30)));
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(root.join("b.txt"), "three\n").unwrap();
        fs::create_dir(&state).unwrap();
        // In place of the socket of a process that was killed.
        fs::write(state.join(SOCKET), "").unwrap();

        let read = |words: &[&str]| -> Vec<Arrival> {
            let words = (words.iter()).map(|word| root.join(word).display().to_string());
            words.map(|word| Arrival::here(&word).unwrap()).collect()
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

        let given = read(&["project", "project/a.txt:2"]);
        let later = thread::spawn(move || start(&state, &given));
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
