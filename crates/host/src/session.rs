//! The helper: a program that does the works of a window beside the files of a project.
//!
//! It consists of two processes. One serves the window, and goes on while the network is
//! away. The other one connects the window with it, and ends with the network. They meet at
//! a socket.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, DirBuilder, File},
    io::{self, Read as _, Write as _},
    net::Shutdown,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt as _, MetadataExt as _, symlink},
            net::{UnixListener, UnixStream},
            process::CommandExt as _,
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::{
    connection,
    errands::{self, Errands},
    line::Line,
    lock,
    place::Place,
    streams::pass_on,
    work::Works,
};

/// Begins what is said at the standard output before the stream. A shell may have printed
/// something else there before.
pub(crate) const MARK: &str = "retrowork-helper: ";
/// Follows the mark, before the version of the helper. The stream begins after this line.
pub(crate) const READY: &str = "ready ";
/// Follows the mark, before the reason why the session is over.
pub(crate) const ENDED: &str = "ended: ";
/// Follows the mark, before why the helper cannot be used.
pub(crate) const FAILED: &str = "failed: ";
/// Follows the mark, before what the user should know.
pub(crate) const NOTE: &str = "note: ";

/// What comes first at the socket: a connection that carries the stream, or the wish that
/// the session ends.
const CARRY: u8 = b'c';
const END: u8 = b'e';

/// How long a helper waits for its window to come back, which includes a weekend.
const PATIENCE: Duration = Duration::from_hours(72);
/// How long it waits for the first time.
const FIRST_PATIENCE: Duration = Duration::from_secs(60);
/// How often it looks meanwhile whether a window could still find it.
const LOOK: Duration = Duration::from_secs(10);
/// How long its works have to end after the window was closed.
const END_LIMIT: Duration = Duration::from_secs(10);
/// How long a shell has to start it.
const START_LIMIT: Duration = Duration::from_secs(10);
/// How long the file of a helper is kept that no window starts any more. Each version of
/// RetroWork brings its own one.
const KEPT: Duration = Duration::from_hours(30 * 24);

/// Has the variable `PATH` as it was before a login shell changed it.
const PATH_BEFORE: &str = "RETROWORK_PATH_BEFORE";

/// The words that the helper is started with: for a new session, whose name follows and
/// those of earlier ones, for one that was started before, and for the process that serves
/// at the socket whose path follows.
pub(crate) const START: &str = "start";
pub(crate) const GO_ON: &str = "go-on";
const SERVE: &str = "serve";

/// Runs the helper as the command line of this process says. `works` are those that a
/// window of the same `version` can ask for.
pub fn main(version: &str, works: impl FnOnce() -> Works) -> ExitCode {
    if let Some(code) = errands::main() {
        return code;
    }
    let words: Vec<_> = env::args_os().skip(1).collect();
    let words: Vec<_> = words.iter().filter_map(|word| word.to_str()).collect();
    let ended = match words[..] {
        [START, name, ref before @ ..] => connect(version, name, Some(before)),
        [GO_ON, name] => connect(version, name, None),
        [SERVE, socket] => match env::var_os(PATH_BEFORE) {
            Some(before) => Err(serve_with_all_folders(socket, &before)),
            None => serve(Path::new(socket), works()),
        },
        _ => Err(io::Error::other(
            "this program is started by RetroWork on the computer or in the container of a project",
        )),
    };
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// Connects the standard input and output with the process that serves a session, until
/// one of them ends. A new session gets a process, and those of the sessions `before` it
/// end, as they have no window any more.
fn connect(version: &str, session: &str, before: Option<&[&str]>) -> io::Result<()> {
    let input = File::from(own(io::stdin())?);
    let mut output = File::from(own(io::stdout())?);
    let mut say = |what: &str, text: &str| {
        let text = text.lines().collect::<Vec<_>>().join(" ");
        writeln!(output, "\n{MARK}{what}{text}")
    };
    let folder = match folder() {
        Ok(folder) => folder,
        Err(error) => return say(FAILED, &error.to_string()),
    };
    let socket = folder.join(session);
    let stream = match (UnixStream::connect(&socket), before) {
        (Ok(stream), _) => {
            lead_to_agent(&socket);
            stream
        }
        (Err(_), None) => return say(ENDED, &last_words(&socket)),
        (Err(_), Some(before)) => {
            for earlier in before {
                end(&folder.join(earlier));
            }
            match start(&socket, lead_to_agent(&socket)) {
                Ok((stream, note)) => {
                    if let Some(note) = note {
                        say(NOTE, note)?;
                    }
                    stream
                }
                Err(error) => return say(FAILED, &error.to_string()),
            }
        }
    };
    (&stream).write_all(&[CARRY])?;
    say(READY, version)?;

    let from_window = stream.try_clone()?;
    thread::Builder::new().name("input".into()).spawn(move || {
        let _ = pass_on(&mut &input, &mut &from_window);
        // Without a window there is nobody to hear the rest.
        let _ = from_window.shutdown(Shutdown::Both);
    })?;
    pass_on(&mut &stream, &mut output)
}

/// A standard stream without a buffer.
fn own(stream: impl AsFd) -> io::Result<OwnedFd> {
    stream.as_fd().try_clone_to_owned()
}

/// The folder for the sockets of this user, which nobody else can use.
fn folder() -> io::Result<PathBuf> {
    let user = rustix::process::getuid().as_raw();
    let folder = env::temp_dir().join(format!("retrowork-{user}"));
    match DirBuilder::new().mode(0o700).create(&folder) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let found = fs::symlink_metadata(&folder)?;
            if !found.is_dir() || found.uid() != user || found.mode() & 0o077 != 0 {
                let folder = folder.display();
                return Err(io::Error::other(format!("others can use {folder}")));
            }
        }
        made => made.map_err(|error| {
            let folder = folder.display();
            io::Error::other(format!("cannot create {folder}: {error}"))
        })?,
    }
    Ok(folder)
}

/// Where a serving process writes its errors.
fn errors(socket: &Path) -> PathBuf {
    socket.with_extension("log")
}

/// What a process wrote before it ended, if it did.
fn last_words(socket: &Path) -> String {
    let words = fs::read(errors(socket)).unwrap_or_default();
    let words = String::from_utf8_lossy(&words[words.len().saturating_sub(2000)..]).into_owned();
    match words.trim() {
        "" => "the helper was stopped, or the computer was started again".into(),
        words => words.into(),
    }
}

/// Where the programs of a session find the agent with the SSH keys of the user.
fn agent(socket: &Path) -> PathBuf {
    socket.with_extension("agent")
}

/// Leads the programs of a session to the agent that comes with this connection, if there
/// is one. With the next connection it is at another path.
fn lead_to_agent(socket: &Path) -> Option<PathBuf> {
    let (here, link) = (env::var_os("SSH_AUTH_SOCK")?, agent(socket));
    let _ = fs::remove_file(&link);
    symlink(here, &link).ok()?;
    Some(link)
}

/// Ends the process that serves an earlier session, and deletes what one that was killed
/// has left.
fn end(socket: &Path) {
    let mut left = vec![errors(socket), agent(socket)];
    match UnixStream::connect(socket) {
        // It deletes the socket itself.
        Ok(mut stream) => {
            let _ = stream.write_all(&[END]);
        }
        Err(_) => left.push(socket.to_owned()),
    }
    for left in left {
        let _ = fs::remove_file(left);
    }
}

/// Starts a process that serves a session, whose programs find SSH keys at `agent`.
/// Returns the connection with it, and what the user should know about the start.
fn start(socket: &Path, agent: Option<PathBuf>) -> io::Result<(UnixStream, Option<&'static str>)> {
    // One that was killed leaves its socket.
    let _ = fs::remove_file(socket);
    let program = env::current_exe()?;
    forget_old_helpers(&program);
    // The shell of the user knows where their tools are.
    let shell = login_shell();
    let agent = agent.map(|agent| ("SSH_AUTH_SOCK", agent));
    if let Some(shell) = &shell {
        let mut command = through_shell(shell, &program, socket)?;
        command.envs(agent.clone());
        if let Ok(stream) = start_with(command, socket) {
            return Ok((stream, None));
        }
    }
    let mut command = Command::new(&program);
    command.arg(SERVE).arg(socket).envs(agent);
    let note = "Your login shell did not start the helper, so programs that it adds to PATH may be missing";
    Ok((start_with(command, socket)?, shell.map(|_| note)))
}

/// Deletes the files of other helpers that were not started for a long time.
fn forget_old_helpers(program: &Path) {
    let now = SystemTime::now();
    // Tells when this one was started.
    let _ = File::open(program).and_then(|file| file.set_modified(now));
    let folder = program
        .parent()
        .and_then(|folder| fs::read_dir(folder).ok());
    for found in folder.into_iter().flatten().flatten() {
        let is_old = (found.metadata().and_then(|found| found.modified()))
            .is_ok_and(|started| now.duration_since(started).is_ok_and(|age| age > KEPT));
        if is_old && found.file_name().as_encoded_bytes().starts_with(b"helper-") {
            let _ = fs::remove_file(found.path());
        }
    }
}

/// The shell of the user, which the environment in a container does not have.
fn login_shell() -> Option<OsString> {
    env::var_os("SHELL").or_else(|| {
        let user = rustix::process::getuid().as_raw().to_string();
        let users = fs::read_to_string("/etc/passwd").ok()?;
        let user = (users.lines()).find(|line| line.split(':').nth(2) == Some(&user))?;
        let shell = user.rsplit(':').next()?;
        Path::new(shell).is_absolute().then(|| shell.into())
    })
}

/// Lets a shell read all its settings before it starts the program.
fn through_shell(shell: &OsStr, program: &Path, socket: &Path) -> io::Result<Command> {
    let words = [program, Path::new(SERVE), socket].map(|word| word.to_string_lossy());
    let line = shlex::try_join(words.iter().map(AsRef::as_ref)).map_err(io::Error::other)?;
    let mut command = Command::new(shell);
    // The C shell takes this option only alone.
    if !shell.as_encoded_bytes().ends_with(b"csh") {
        command.arg("-l");
    }
    command
        .args(["-i", "-c", &format!("exec {line}")])
        .env("SHELL", shell)
        .env(PATH_BEFORE, env::var_os("PATH").unwrap_or_default());
    Ok(command)
}

/// Starts this program again, which then finds programs where the login shell wants them
/// and also where they were before it. Comes back only when that is not possible.
fn serve_with_all_folders(socket: &str, before: &OsStr) -> io::Error {
    let shell = env::var_os("PATH").unwrap_or_default();
    match env::current_exe() {
        Ok(program) => Command::new(program)
            .args([SERVE, socket])
            .env("PATH", all_folders(&shell, before))
            .env_remove(PATH_BEFORE)
            .exec(),
        Err(error) => error,
    }
}

/// The folders of a login shell for programs, and those from before that it has left out.
/// The latter are where they were, as seen from their neighbours. In a container they
/// have the tools of its image.
fn all_folders(shell: &OsStr, before: &OsStr) -> OsString {
    let mut folders: Vec<_> = env::split_paths(shell).collect();
    let mut next = 0;
    for folder in env::split_paths(before) {
        let known = folders.iter().position(|known| *known == folder);
        let at = known.unwrap_or_else(|| {
            folders.insert(next, folder);
            next
        });
        next = at + 1;
    }
    env::join_paths(folders).unwrap_or_else(|_| before.into())
}

/// Where a session begins: in the folder that a container has for its programs, or at home.
fn first_folder() -> PathBuf {
    let here = env::current_dir().ok();
    let here = here.filter(|here| here.parent().is_some());
    here.or_else(env::home_dir).unwrap_or_else(|| "/".into())
}

fn start_with(mut command: Command, socket: &Path) -> io::Result<UnixStream> {
    let errors = errors(socket);
    let _ = fs::remove_file(&errors);
    // What is added later begins at the start again when the file was emptied.
    let errors = File::options().create(true).append(true).open(errors)?;
    let mut process = command
        .current_dir(first_folder())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors)
        .spawn()?;
    let begin = Instant::now();
    loop {
        if let Ok(stream) = UnixStream::connect(socket) {
            return Ok(stream);
        }
        if process.try_wait()?.is_some() {
            return Err(io::Error::other(last_words(socket)));
        }
        if begin.elapsed() > START_LIMIT {
            let _ = process.kill();
            let _ = process.wait();
            return Err(io::Error::other("it did not start in time"));
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Does the works of a window that connects at `socket`, until the window is closed or
/// stays away for too long.
fn serve(socket: &Path, mut works: Works) -> io::Result<()> {
    // Goes on when the terminal or the connection that it was started from ends.
    let _ = rustix::process::setsid();
    let listener = UnixListener::bind(socket)?;
    // Forgets what the shell said that has started it.
    let _ = File::create(errors(socket));
    let line = Line::default();
    let window = Arc::<Window>::default();
    let (reached, expected) = ((line.clone(), Arc::clone(&window)), line.clone());
    thread::Builder::new()
        .name("connections".into())
        .spawn(move || accept(&listener, &reached.0, &reached.1))?;
    let (path, awaited) = (socket.to_owned(), Arc::clone(&window));
    thread::Builder::new()
        .name("patience".into())
        .spawn(move || expect(&expected, &awaited, &path, LOOK))?;

    works.share(Errands::of_this_program());
    let place = Place::this_computer(works);
    let served = connection::serve(&place, line.clone(), line.clone());
    if !place.close(END_LIMIT) {
        place.kill_programs();
    }
    for left in [socket, &agent(socket)] {
        let _ = fs::remove_file(left);
    }
    if served.is_ok() {
        let _ = fs::remove_file(errors(socket));
    }
    // A window that is still connected knows now that nothing of it is left here.
    line.finish();
    window.leave(END_LIMIT);
    served
}

/// The connection with the window.
#[derive(Default)]
struct Window {
    state: Mutex<Connected>,
    /// Notified when a connection begins or ends.
    changed: Condvar,
}

impl Window {
    /// Waits until the last connection has ended, at most as long as `limit`.
    fn leave(&self, limit: Duration) {
        let state = lock(&self.state);
        let is_there = |state: &mut Connected| state.stream.is_some();
        drop(self.changed.wait_timeout_while(state, limit, is_there));
    }
}

#[derive(Default)]
struct Connected {
    /// How many connections there were, and the last one while it is there.
    count: u64,
    stream: Option<UnixStream>,
}

/// Lets the newest connection carry the stream.
fn accept(listener: &UnixListener, line: &Line, window: &Arc<Window>) {
    for mut stream in listener.incoming().flatten() {
        let mut first = [0];
        let _ = stream.set_read_timeout(Some(START_LIMIT));
        if stream.read_exact(&mut first).is_err() || stream.set_read_timeout(None).is_err() {
            continue;
        }
        if first == [END] {
            line.break_off("the window was closed");
            continue;
        }
        let Ok(kept) = stream.try_clone() else {
            continue;
        };
        let mut state = lock(&window.state);
        state.count += 1;
        let count = state.count;
        if let Some(earlier) = state.stream.replace(kept) {
            // The network may not have told it that its window is gone.
            let _ = earlier.shutdown(Shutdown::Both);
        }
        drop(state);
        window.changed.notify_all();
        let (line, window) = (line.clone(), Arc::clone(window));
        let carry = move || {
            let _ = line.carry(&stream, &stream);
            let _ = stream.shutdown(Shutdown::Both);
            let mut state = lock(&window.state);
            if state.count == count {
                state.stream = None;
            }
            window.changed.notify_all();
        };
        let _ = thread::Builder::new()
            .name("connection".into())
            .spawn(carry);
    }
}

/// Gives the stream up when no window comes for too long, or when none can find `socket`
/// any more, for which it looks after each `pause`.
fn expect(line: &Line, window: &Window, socket: &Path, pause: Duration) {
    let mut state = lock(&window.state);
    let mut alone = Duration::ZERO;
    loop {
        let limit = match state.count {
            0 => FIRST_PATIENCE,
            _ => PATIENCE,
        };
        let came = (window.changed)
            .wait_timeout_while(state, pause, |state| state.stream.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        state = came.0;
        if came.1.timed_out() {
            alone += pause;
            if alone >= limit || !socket.exists() {
                return line.break_off("the window did not come back");
            }
            continue;
        }
        state = (window.changed)
            .wait_while(state, |state| state.stream.is_some())
            .unwrap_or_else(PoisonError::into_inner);
        alone = Duration::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_ends_when_no_window_can_find_it() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("one");
        fs::write(&socket, "").unwrap();
        let line = Line::default();
        let pause = Duration::from_millis(1);
        thread::scope(|scope| {
            let waits = scope.spawn(|| expect(&line, &Window::default(), &socket, pause));
            thread::sleep(20 * pause);
            assert!(!line.is_finished());
            fs::remove_file(&socket).unwrap();
            waits.join().unwrap();
        });
        assert!(line.is_finished());
    }

    #[test]
    fn folders_for_programs_that_a_login_shell_leaves_out_stay() {
        let all = |shell: &str, before: &str| {
            let all = all_folders(shell.as_ref(), before.as_ref());
            all.into_string().unwrap()
        };
        // The shell of an image forgets the tools of the image.
        assert_eq!(
            all(
                "/usr/local/bin:/usr/bin",
                "/cargo/bin:/usr/local/bin:/usr/bin:/bin"
            ),
            "/cargo/bin:/usr/local/bin:/usr/bin:/bin"
        );
        // The tools of the user stay the first ones.
        assert_eq!(
            all("/home/me/bin:/usr/bin", "/usr/bin:/usr/sbin"),
            "/home/me/bin:/usr/bin:/usr/sbin"
        );
        assert_eq!(all("/a:/b", "/a:/b"), "/a:/b");
        assert_eq!(all("/a", "/b"), "/b:/a");
    }
}
