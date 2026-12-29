//! Running external tools such as compilers and test runners.
//!
//! [`spawn`] starts a process and streams its output, and [`follow`] does so on
//! the thread that calls it. [`capture`] runs one to completion and returns what
//! it printed. [`Process`] starts a long-running tool, such as a language
//! server, that a caller talks to over its standard input and output. All run
//! beside the files, and need a [`Place`] that has programs.
//!
//! # What the runner guarantees
//!
//! - **Bounded memory.** Output lines are cut at [`MAX_LINE_BYTES`] by default.
//!   [`spawn_with_stdout_limit`] allows larger stdout records and reduces batch
//!   capacity to keep queued output bounded.
//!   Lines travel in batches of at most [`BATCH_LINES`], and at most
//!   [`MAX_PENDING_BATCHES`] batches wait to be consumed. When the consumer
//!   falls behind, the runner stops reading and the tool blocks on its own
//!   output pipe, so a tool that floods its output cannot exhaust memory.
//! - **Prompt delivery.** A partial batch is delivered after
//!   [`BATCH_INTERVAL`], so slow output still appears as it is written.
//! - **A task owns its process group.** The tool runs as the leader of a new
//!   process group, and everything it starts stays in that group unless it
//!   leaves it. When the task ends, by itself or by cancellation, every
//!   process still in the group is killed before the task is reported
//!   finished.
//! - **No tool folder is left behind.** The private folder for
//!   [`ProcessSpec::path_tools`] is removed as soon as the group is killed,
//!   without waiting for a background thread that a program exit would end.
//! - **Cancellation reaches the whole group.** Cancelling sends `SIGTERM` to
//!   the group and `SIGKILL` after [`CANCEL_GRACE`] if the task has not
//!   finished by then, whether or not the leader has already exited.
//!   Dropping a [`TaskHandle`] of an unfinished task kills the group at once.
//! - **The task always finishes.** Exactly one [`TaskEvent::Finished`] is
//!   delivered, after all output. If the leader exits but a process in the
//!   group keeps the output pipes open, that process is killed
//!   [`EXIT_GRACE`] after the exit. Only time in which the runner waits for
//!   lines counts, so a consumer that is behind for long still gets all that
//!   the leader has written.
//! - **No signal reaches another program.** The leader is not reaped until
//!   its group has been killed, so its process id, which is the group id,
//!   cannot be given to another process while signals may still be sent.
//! - **Errors clean up.** If starting a task fails part way, for example
//!   because a thread cannot be created, the group is killed and the leader
//!   reaped before the error is returned.
//!
//! Not provided: a process that leaves the group (`setsid`, `setpgid`) is
//! neither stopped nor waited for; if it keeps a pipe open, the thread
//! reading that pipe lives until it exits. Unix only.

use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    io::PipeWriter,
    io::{BufRead, BufReader, Read, Write},
    ops::Range,
    os::unix::{
        ffi::OsStrExt as _,
        fs::OpenOptionsExt as _,
        process::{CommandExt as _, ExitStatusExt as _},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use rustix::{
    fs::{Access, AtFlags, CWD, accessat},
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid},
};

use serde::{Deserialize, Serialize};

use crate::{
    codes::EscapeCodes,
    place::{Place, Program},
    work::Cancellation,
};

/// Default number of bytes kept from an output line.
pub const MAX_LINE_BYTES: usize = 8 * 1024;
/// Largest stdout record limit supported by the task runner.
pub const MAX_STDOUT_RECORD_BYTES: usize = 256 * 1024;
/// Most lines in one [`Batch`].
pub const BATCH_LINES: usize = 512;
/// Most batches delivered but not yet consumed.
pub const MAX_PENDING_BATCHES: usize = 4;
/// Longest a line waits before a partial batch is delivered.
pub const BATCH_INTERVAL: Duration = Duration::from_millis(30);
/// Time between `SIGTERM` and `SIGKILL` when a task is cancelled.
pub const CANCEL_GRACE: Duration = Duration::from_secs(2);
/// How long output is still collected after the tool itself has exited.
pub const EXIT_GRACE: Duration = Duration::from_secs(2);
/// Most lines that are collected after the tool itself has exited. It cannot have written
/// so many that were not read yet, because each of its pipes has room for 64 KiB. More come
/// from a process that it left running.
const MOST_LATE_LINES: usize = 200_000;

/// A tool invocation: what to run, where, and with which environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpec {
    /// The program to run.
    pub program: String,
    /// The arguments, without the program.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Variables set on top of the inherited environment.
    pub env: BTreeMap<String, String>,
    /// Variables removed from the inherited environment.
    pub env_remove: Vec<String>,
    /// Executables to make available before the effective PATH, by file name.
    pub path_tools: BTreeMap<String, PathBuf>,
    /// Inserts the effective PATH assignment at this argument index if a launcher rewrites PATH.
    pub path_assignment: Option<usize>,
    /// Exposes the private tool directory to the process under this variable name.
    pub tool_path_env: Option<String>,
    /// Sends standard error into the standard output pipe, so that lines
    /// keep the order the tool and its children wrote them in, also across
    /// the two streams. They are then all reported as [`Stream::Stdout`].
    /// Tasks and captures honour it; [`Process`] keeps the streams apart.
    pub merge_output: bool,
}

impl ProcessSpec {
    /// Runs `program` in `cwd` with the inherited environment and no arguments.
    pub fn new(program: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            path_tools: BTreeMap::new(),
            path_assignment: None,
            tool_path_env: None,
            merge_output: false,
        }
    }

    /// Appends arguments.
    pub fn args<S: Into<String>>(mut self, args: impl IntoIterator<Item = S>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// The logical invocation, quoted for a POSIX shell. Launch-time
    /// environment and the generated PATH assignment are omitted.
    pub fn command_line(&self) -> String {
        let program = shlex::try_quote(&self.program)
            .map_or_else(|_| self.program.clone(), |quoted| quoted.into_owned());
        std::iter::once(program)
            .chain(
                self.args
                    .iter()
                    .map(|argument| shell_word(argument).into_owned()),
            )
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `before` are the words of a program that starts this one.
    fn command(&self, tools: Option<&Path>, before: &[OsString]) -> Result<Command, String> {
        let mut command = match before {
            [starter, words @ ..] => {
                let mut command = Command::new(starter);
                command.args(words).arg(&self.program);
                command
            }
            [] => Command::new(&self.program),
        };
        command.current_dir(&self.cwd);
        for name in &self.env_remove {
            command.env_remove(name);
        }
        command.envs(&self.env);
        if let (Some(tools), Some(variable)) = (tools, &self.tool_path_env) {
            command.env(variable, tools);
        }
        if tools.is_none() && self.path_assignment.is_none() {
            command.args(&self.args);
            return Ok(command);
        }
        let path = self
            .env
            .get("PATH")
            .map(std::ffi::OsString::from)
            .or_else(|| {
                if self.env_remove.iter().any(|name| name == "PATH") {
                    None
                } else {
                    std::env::var_os("PATH")
                }
            });
        let paths = tools
            .map(Path::to_path_buf)
            .into_iter()
            .chain(path.iter().flat_map(std::env::split_paths));
        let path = std::env::join_paths(paths)
            .map_err(|error| format!("cannot set PATH for `{}`: {error}", self.program))?;
        command.env("PATH", &path);
        if let Some(index) = self.path_assignment {
            let (before, after) = self
                .args
                .split_at_checked(index)
                .ok_or("invalid PATH argument position")?;
            let mut assignment = std::ffi::OsString::from("PATH=");
            assignment.push(path);
            command.args(before).arg(assignment).args(after);
        } else {
            command.args(&self.args);
        }
        Ok(command)
    }

    /// Creates a private directory containing only the selected executable names.
    fn tool_path(&self) -> Result<Option<tempfile::TempDir>, String> {
        if self.path_tools.is_empty() && self.tool_path_env.is_none() {
            return Ok(None);
        }
        let directory = tempfile::Builder::new()
            .prefix("retrowork-tools-")
            .tempdir()
            .map_err(|error| format!("cannot prepare selected tools: {error}"))?;
        for (name, target) in &self.path_tools {
            if Path::new(name).file_name() != Some(name.as_ref()) || !target.is_absolute() {
                return Err(format!("invalid executable selection: {name}"));
            }
            let target = shlex::bytes::try_quote(target.as_os_str().as_bytes())
                .map_err(|error| format!("cannot quote selected {name}: {error}"))?;
            // Exec the original path so wrappers see their own directory in $0.
            let mut script = Vec::from(&b"#!/bin/sh\nexec "[..]);
            script.extend_from_slice(&target);
            script.extend_from_slice(b" \"$@\"\n");
            let launcher = directory.path().join(name);
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .open(&launcher)
                .and_then(|mut file| file.write_all(&script))
                .map_err(|error| format!("cannot select {name}: {error}"))?;
            // A PATH search can skip an inaccessible launcher and use another tool.
            accessat(CWD, &launcher, Access::EXEC_OK, AtFlags::EACCESS).map_err(|error| {
                format!(
                    "cannot execute selected tool {name} from {}: {error}. Set TMPDIR to a writable directory that allows execution and restart RetroWork.",
                    directory.path().display()
                )
            })?;
        }
        Ok(Some(directory))
    }
}

/// `word` as a POSIX shell reads it back as one argument after the command
/// name. Words of letters, digits and `+-./:@]_=,%` mean nothing special
/// there and stay as they are, so `--features=a,b` reads as typed; every
/// other word is quoted by shlex. A word with a NUL character, which no
/// process can receive, is returned unchanged.
pub fn shell_word(word: &str) -> std::borrow::Cow<'_, str> {
    let plain = !word.is_empty()
        && (word.bytes())
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-./:@]_=,%".contains(&byte));
    if plain {
        return std::borrow::Cow::Borrowed(word);
    }
    shlex::try_quote(word).unwrap_or(std::borrow::Cow::Borrowed(word))
}

/// Which pipe a line came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// One line of tool output, without its line ending.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputLine {
    /// The pipe the line was read from.
    pub stream: Stream,
    /// The line's text, without the escape codes of a terminal.
    pub text: String,
    /// The parts of the text for which the tool chose a look.
    #[serde(with = "crate::codes::styles")]
    pub styles: Vec<(Range<usize>, anstyle::Style)>,
    /// Whether the line exceeded the limit selected for its stream and was cut.
    pub truncated: bool,
}

/// How a task ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskOutcome {
    /// The tool exited by itself with this status code.
    Exited(i32),
    /// The tool was ended by this signal, not by a cancellation.
    Signalled(i32),
    /// [`TaskHandle::cancel`] was called before the tool exited.
    Cancelled,
}

impl TaskOutcome {
    /// Whether the tool exited by itself with status 0.
    pub fn succeeded(&self) -> bool {
        *self == TaskOutcome::Exited(0)
    }
}

/// Lines delivered together. Holding a batch counts against
/// [`MAX_PENDING_BATCHES`] until it is dropped, so a consumer that queues
/// batches for later processing must drop each one when it is done.
#[derive(Debug)]
pub struct Batch {
    /// The lines of this batch, in arrival order.
    pub lines: Vec<OutputLine>,
    _credit: Credit,
}

/// What a running task reports, in order: any number of `Output` events,
/// then exactly one `Finished`.
#[derive(Debug)]
pub enum TaskEvent {
    /// A batch of output lines.
    Output(Batch),
    /// The task ended; always the last event.
    Finished {
        /// How the task ended.
        outcome: TaskOutcome,
        /// From start to the tool's exit.
        duration: Duration,
    },
}

/// Counts batches that were delivered but not yet dropped.
#[derive(Debug, Default)]
struct Pending {
    count: Mutex<usize>,
    released: Condvar,
}

impl Pending {
    fn acquire(self: &Arc<Self>) -> Credit {
        let mut count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        while *count >= MAX_PENDING_BATCHES {
            count = self
                .released
                .wait(count)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *count += 1;
        Credit(Arc::clone(self))
    }
}

#[derive(Debug)]
struct Credit(Arc<Pending>);

impl Drop for Credit {
    fn drop(&mut self) {
        *self.0.count.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.released.notify_all();
    }
}

/// How the leader of a group ended.
#[derive(Clone, Copy, Debug)]
struct Exit {
    code: Option<i32>,
    signal: Option<i32>,
    at: Instant,
}

/// A started tool: the leader of a new process group.
///
/// The leader is observed with `waitid(WNOWAIT)`, which leaves it a zombie,
/// and is reaped only by [`Group::finish`]. While it is unreaped its process
/// id, which is the group id, stays allocated, so a signal to the group can
/// only reach the tool and its descendants. Dropping a group finishes it.
#[derive(Debug)]
pub(crate) struct Group {
    pid: Pid,
    /// Taken by cleanup before releasing the lock and reaping the leader.
    leader: Mutex<Option<Child>>,
    /// The folder of selected tools, until the tool needs it no longer.
    tool_path: Mutex<Option<tempfile::TempDir>>,
    adapter_status: Option<tempfile::NamedTempFile>,
    cleanup: Mutex<()>,
}

/// The pipe a started group's standard output, and merged error, is read from.
type Output = Box<dyn Read + Send>;

/// A started group and the pipes to its standard input, output and error,
/// each when it was piped separately.
type Launched = (
    Arc<Group>,
    Option<ChildStdin>,
    Option<ChildStdout>,
    Option<ChildStderr>,
);

/// What a debug adapter is started with, and the file that tells how it ended.
type Supervisor = (Vec<OsString>, tempfile::NamedTempFile);

impl Program for Group {
    fn kill(&self) {
        if self.adapter_status.is_some() {
            self.stop_supervisor();
        } else {
            self.signal(Signal::KILL);
        }
    }
}

impl Group {
    /// Starts `spec` with piped output as the leader of a new group. With
    /// [`ProcessSpec::merge_output`], standard error shares the returned
    /// output pipe and has none of its own.
    fn start(
        place: &Place,
        spec: &ProcessSpec,
    ) -> Result<(Arc<Self>, Output, Option<ChildStderr>), String> {
        if !spec.merge_output {
            let (group, _, stdout, stderr) = Self::launch(place, spec, false, None, None)?;
            let stdout = stdout.expect("stdout was piped");
            return Ok((group, Box::new(stdout), stderr));
        }
        let (output, writer) =
            std::io::pipe().map_err(|error| format!("cannot create an output pipe: {error}"))?;
        let (group, ..) = Self::launch(place, spec, false, Some(writer), None)?;
        Ok((group, Box::new(output), None))
    }

    /// Starts `spec` like [`Self::start`]; with `input`, its standard input is
    /// piped too and returned. With `output`, standard output and standard
    /// error both write to it; otherwise each gets its own pipe.
    fn launch(
        place: &Place,
        spec: &ProcessSpec,
        input: bool,
        output: Option<PipeWriter>,
        supervisor: Option<Supervisor>,
    ) -> Result<Launched, String> {
        let starting = place
            .start_program()
            .map_err(|error| format!("cannot start `{}`: {error}", spec.program))?;
        let tool_path = spec.tool_path()?;
        let (words, adapter_status) = supervisor.unzip();
        let tools = tool_path.as_ref().map(tempfile::TempDir::path);
        let mut command = spec.command(tools, &words.unwrap_or_default())?;
        command.stdin(if input { Stdio::piped() } else { Stdio::null() });
        match output {
            Some(writer) => {
                let copy = writer
                    .try_clone()
                    .map_err(|error| format!("cannot share the output pipe: {error}"))?;
                command.stdout(copy).stderr(writer);
            }
            None => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
            }
        }
        let launched = Self::spawn(command, tool_path, adapter_status)
            .map_err(|error| format!("cannot start `{}`: {error}", spec.program))?;
        let group: Arc<dyn Program> = Arc::clone(&launched.0) as _;
        starting.has_started(&group);
        Ok(launched)
    }

    /// Starts the configured command in a new group and takes its pipes.
    fn spawn(
        mut command: Command,
        tool_path: Option<tempfile::TempDir>,
        adapter_status: Option<tempfile::NamedTempFile>,
    ) -> std::io::Result<Launched> {
        command.process_group(0);
        let mut child = command.spawn()?;
        // Close this process's copies of any redirected pipe ends.
        drop(command);
        let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other("unusable process id"));
        };
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        Ok((
            Arc::new(Self {
                pid,
                leader: Mutex::new(Some(child)),
                tool_path: Mutex::new(tool_path),
                adapter_status,
                cleanup: Mutex::new(()),
            }),
            stdin,
            stdout,
            stderr,
        ))
    }

    fn leader(&self) -> std::sync::MutexGuard<'_, Option<Child>> {
        self.leader.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `signal` to every process in the group, unless the group has
    /// been finished.
    fn signal(&self, signal: Signal) {
        let leader = self.leader();
        if leader.is_some() {
            // Fails only when no process is left in the group.
            let _ = kill_process_group(self.pid, signal);
        }
        drop(leader);
        if signal == Signal::KILL {
            self.remove_tools();
        }
    }

    /// Removes the folder of selected tools. Does nothing the second time.
    fn remove_tools(&self) {
        let tools = &self.tool_path;
        drop(tools.lock().unwrap_or_else(PoisonError::into_inner).take());
    }

    /// How the leader ended, without reaping it. With `block`, waits for it.
    /// `None` while it runs, or when it was already reaped.
    fn exit(&self, block: bool) -> Option<Exit> {
        exit_of(self.pid, block)
    }

    fn stop_supervisor(&self) -> bool {
        let leader = self.leader();
        if leader.is_some() {
            let _ = rustix::process::kill_process(self.pid, Signal::TERM);
        }
        leader.is_some()
    }

    /// Stops the owned processes and reaps the leader. Idempotent.
    fn finish(&self) -> Option<ExitStatus> {
        let _cleanup = self.cleanup.lock().unwrap_or_else(PoisonError::into_inner);
        if self.adapter_status.is_some() && self.stop_supervisor() {
            // Keep the supervisor alive until it has reaped its descendants.
            // Wait without the mutex so a stop request can return immediately.
            let _ = self.exit(true);
        }
        let mut child = {
            let mut leader = self.leader();
            let child = leader.take()?;
            if self.adapter_status.is_none() {
                let _ = kill_process_group(self.pid, Signal::KILL);
            }
            child
        };
        let status = child.wait().ok();
        self.remove_tools();
        status
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.finish();
    }
}

/// How a child of this program ended, see [`Group::exit`].
fn exit_of(leader: Pid, block: bool) -> Option<Exit> {
    let mut options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    if !block {
        options |= WaitIdOptions::NOHANG;
    }
    loop {
        match waitid(WaitId::Pid(leader), options) {
            Ok(Some(status)) => {
                return Some(Exit {
                    code: status.exit_status(),
                    signal: status.terminating_signal(),
                    at: Instant::now(),
                });
            }
            Ok(None) => return None,
            Err(error) if error == rustix::io::Errno::INTR => {}
            Err(_) => return None,
        }
    }
}

#[derive(Debug)]
struct Shared {
    group: Arc<Group>,
    cancelled: AtomicBool,
    exit: Mutex<Option<Exit>>,
    /// Notified when the leader exits and when the task finishes.
    changed: Condvar,
    finished: AtomicBool,
}

impl Shared {
    fn exit(&self) -> Option<Exit> {
        *self.exit.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mark_finished(&self) {
        let _exit = self.exit.lock().unwrap_or_else(PoisonError::into_inner);
        self.finished.store(true, Ordering::SeqCst);
        self.changed.notify_all();
    }

    /// Waits until the task has finished or `limit` has passed.
    fn wait_finished(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut exit = self.exit.lock().unwrap_or_else(PoisonError::into_inner);
        while !self.finished.load(Ordering::SeqCst) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            exit = self
                .changed
                .wait_timeout(exit, remaining)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

/// Controls a task started by [`spawn`].
#[derive(Debug)]
pub struct TaskHandle {
    shared: Arc<Shared>,
}

impl TaskHandle {
    /// Stops the tool and everything in its process group: `SIGTERM` now,
    /// `SIGKILL` after [`CANCEL_GRACE`] unless the task has finished by
    /// then. The task finishes as [`TaskOutcome::Cancelled`] unless the
    /// leader had already exited by itself. Does nothing once the task has
    /// finished.
    pub fn cancel(&self) {
        if self.is_finished() || self.shared.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.group.signal(Signal::TERM);
        let shared = Arc::clone(&self.shared);
        let escalation = thread::Builder::new()
            .name("task-cancel".into())
            .spawn(move || {
                if !shared.wait_finished(CANCEL_GRACE) {
                    shared.group.signal(Signal::KILL);
                }
            });
        if escalation.is_err() {
            // Without a timer there is no grace period.
            self.shared.group.signal(Signal::KILL);
        }
    }

    /// Whether `Finished` has been delivered.
    pub fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::SeqCst)
    }

    /// Process id of the tool, which is also its process group id.
    pub fn pid(&self) -> u32 {
        self.shared.group.pid.as_raw_nonzero().get().unsigned_abs()
    }
}

impl Drop for TaskHandle {
    fn drop(&mut self) {
        if !self.is_finished() {
            self.shared.cancelled.store(true, Ordering::SeqCst);
            self.shared.group.signal(Signal::KILL);
        }
    }
}

fn outcome(exit: Exit, cancelled: bool) -> TaskOutcome {
    match (exit.code, exit.signal) {
        _ if cancelled => TaskOutcome::Cancelled,
        (Some(code), _) => TaskOutcome::Exited(code),
        (None, signal) => TaskOutcome::Signalled(signal.unwrap_or_default()),
    }
}

/// Lines of error output a [`Process`] keeps; older lines are dropped.
pub const STDERR_TAIL_LINES: usize = 20;

/// A long-running tool that talks over its standard input and output, such as
/// a language server, started by [`Process::start`].
///
/// It has the same process-group guarantees as a task: the leader is not
/// reaped until its group has been killed, so [`Self::kill`] can never signal
/// another program. Its error output is read on a background thread, and only
/// the last [`STDERR_TAIL_LINES`] lines, each cut at [`MAX_LINE_BYTES`], are
/// kept for error messages. Clones share the process; it is killed when
/// [`Self::kill`] is called or the last clone is dropped.
#[derive(Clone, Debug)]
pub struct Process {
    group: Arc<Group>,
    stderr: Arc<ErrorTail>,
}

/// The error output a [`Process`] keeps while its reader thread fills it.
#[derive(Debug, Default)]
struct ErrorTail {
    /// The last lines read, and whether the output has been read to its end.
    read: Mutex<(VecDeque<String>, bool)>,
    /// Notified once the output has ended.
    ended: Condvar,
}

impl ErrorTail {
    fn read(&self) -> std::sync::MutexGuard<'_, (VecDeque<String>, bool)> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads `output` to its end, keeping the last [`STDERR_TAIL_LINES`]. `heard` gets
    /// each line at once.
    fn fill(&self, output: impl Read, mut heard: impl FnMut(&str)) {
        let mut reader = BufReader::new(output);
        let mut codes = EscapeCodes::default();
        while let Ok(Some(line)) =
            read_line(&mut reader, &mut codes, Stream::Stderr, MAX_LINE_BYTES)
        {
            heard(&line.text);
            let lines = &mut self.read().0;
            if lines.len() == STDERR_TAIL_LINES {
                lines.pop_front();
            }
            lines.push_back(line.text);
        }
        self.read().1 = true;
        self.ended.notify_all();
    }
}

impl Process {
    /// Starts `spec` with piped standard streams and returns its input and
    /// output. Fails if the program cannot be started; nothing is left
    /// running then.
    pub fn start(
        place: &Place,
        spec: &ProcessSpec,
    ) -> Result<(Self, ChildStdin, ChildStdout), String> {
        Self::start_and_hear(place, spec, |_| {})
    }

    /// Does the same as [`start`](Self::start). `heard` gets each line of the error output
    /// when it is read, on the thread that does that.
    pub fn start_and_hear(
        place: &Place,
        spec: &ProcessSpec,
        heard: impl FnMut(&str) + Send + 'static,
    ) -> Result<(Self, ChildStdin, ChildStdout), String> {
        Self::start_with_pipes(place, spec, None, heard)
    }

    /// Starts an adapter with a Linux supervisor that adopts only this launch's descendants.
    /// The place has to share [`Errands`](crate::errands::Errands) for that.
    #[cfg(target_os = "linux")]
    pub fn start_debug_adapter(
        place: &Place,
        spec: &ProcessSpec,
    ) -> Result<(Self, ChildStdin, ChildStdout), String> {
        // Preserve immediate spawn errors for explicit paths. PATH lookup and
        // execution errors are reported on the supervisor's stderr.
        if spec.program.contains('/') {
            let path = spec.cwd.join(&spec.program);
            accessat(CWD, &path, Access::EXEC_OK, AtFlags::EACCESS)
                .map_err(|error| format!("cannot start `{}`: {error}", spec.program))?;
        }
        let errands = (place.shared::<crate::errands::Errands>().next())
            .ok_or_else(|| format!("cannot start `{}`: nobody would end it", spec.program))?;
        let status = tempfile::NamedTempFile::new()
            .map_err(|error| format!("cannot create debugger status file: {error}"))?;
        let words = crate::supervisor::words(errands, status.path());
        Self::start_with_pipes(place, spec, Some((words, status)), |_| {})
    }

    fn start_with_pipes(
        place: &Place,
        spec: &ProcessSpec,
        supervisor: Option<Supervisor>,
        heard: impl FnMut(&str) + Send + 'static,
    ) -> Result<(Self, ChildStdin, ChildStdout), String> {
        let (group, stdin, stdout, stderr) = Group::launch(place, spec, true, None, supervisor)?;
        let (stdout, stderr) = (
            stdout.expect("stdout was piped"),
            stderr.expect("stderr was piped"),
        );
        let tail = Arc::new(ErrorTail::default());
        let kept = Arc::clone(&tail);
        thread::Builder::new()
            .name("process-stderr".into())
            .spawn(move || kept.fill(stderr, heard))
            .map_err(|error| {
                group.finish();
                format!(
                    "cannot start a reader thread for `{}`: {error}",
                    spec.program
                )
            })?;
        let process = Self {
            group,
            stderr: tail,
        };
        Ok((process, stdin.expect("stdin was piped"), stdout))
    }

    /// Process id of the tool, which is also its process group id.
    pub fn pid(&self) -> u32 {
        self.group.pid.as_raw_nonzero().get().unsigned_abs()
    }

    /// Waits up to `limit` for the tool to exit, without reaping it, and says
    /// how it ended. `None` if it is still running after `limit`, or at once
    /// if it was already killed.
    pub fn wait(&self, limit: Duration) -> Option<TaskOutcome> {
        let deadline = Instant::now() + limit;
        loop {
            let leader = self.group.leader();
            if leader.is_none() {
                return None;
            }
            if let Some(exit) = self.group.exit(false) {
                return Some(outcome(exit, false));
            }
            drop(leader);
            let remaining = deadline.checked_duration_since(Instant::now())?;
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }

    /// Kills the tool and everything left in its process group, then reaps
    /// it. Does nothing the second time.
    pub fn kill(&self) {
        self.group.finish();
    }

    /// Kills what the tool has started as soon as the tool itself exits, so that
    /// its output ends then.
    pub fn end_group_on_exit(&self) -> Result<(), String> {
        // Does not keep the tool alive when nobody else holds it.
        let (leader, group) = (self.group.pid, Arc::downgrade(&self.group));
        thread::Builder::new()
            .name("process-wait".into())
            .spawn(move || {
                exit_of(leader, true);
                if let Some(group) = group.upgrade() {
                    group.finish();
                }
            })
            .map(drop)
            .map_err(|error| format!("cannot start a waiter thread: {error}"))
    }

    /// Signals the tool's process group without waiting. The owner still
    /// reaps the process by dropping its last handle or calling `kill`.
    pub fn request_kill(&self) {
        self.group.signal(Signal::KILL);
    }

    /// Removes the folder of [`ProcessSpec::path_tools`] while the tool is
    /// still exiting. Call this only after telling the tool to stop: it can
    /// find none of the selected tools by name afterwards. A program exit
    /// before the process is reaped then leaves nothing behind.
    pub fn release_tools(&self) {
        self.group.remove_tools();
    }

    /// Requests teardown without waiting for the Linux supervisor.
    pub fn stop_debugger(&self) {
        if self.group.adapter_status.is_some() {
            self.group.stop_supervisor();
        } else {
            self.kill();
        }
    }

    /// Waits for debugger cleanup and returns the adapter's own exit status, if known.
    pub fn finish_debugger(&self) -> Option<TaskOutcome> {
        // Give an adapter that closes stdout as it exits time to report its status.
        let outcome = self.wait(Duration::from_millis(150));
        let status = self.group.finish();
        let Some(file) = &self.group.adapter_status else {
            return outcome;
        };
        if let Ok(text) = std::fs::read_to_string(file.path())
            && let Ok(code) = text.parse::<i16>()
        {
            return Some(if code < 0 {
                TaskOutcome::Signalled(-i32::from(code))
            } else {
                TaskOutcome::Exited(i32::from(code))
            });
        }
        // An empty file means the adapter was still running when stopped.
        // A failing supervisor can also report its own startup error on stderr.
        let status = status?;
        if status.success() {
            None
        } else {
            Some(match status.code() {
                Some(code) => TaskOutcome::Exited(code),
                None => TaskOutcome::Signalled(status.signal().unwrap_or_default()),
            })
        }
    }

    /// Copies the error lines read so far without waiting for the stream to close.
    pub fn stderr_snapshot(&self) -> Vec<String> {
        self.stderr.read().0.iter().cloned().collect()
    }

    /// The last lines the tool wrote to its error output, oldest first.
    ///
    /// The output is read on another thread, so this first waits up to
    /// `limit` for it to end, which it does once the tool and everything
    /// holding it has exited, as after [`Self::kill`]. A process that left
    /// the group may hold it longer; then the lines read so far are returned.
    pub fn stderr_tail(&self, limit: Duration) -> Vec<String> {
        let (read, _) = self
            .stderr
            .ended
            .wait_timeout_while(self.stderr.read(), limit, |(_, ended)| !*ended)
            .unwrap_or_else(PoisonError::into_inner);
        read.0.iter().cloned().collect()
    }
}

/// Starts `spec` and delivers its output and outcome to `sink` on a runner
/// thread. Fails, without calling `sink`, if the process or one of the
/// runner's threads cannot be started; the process is then stopped.
pub fn spawn(
    place: &Place,
    spec: &ProcessSpec,
    sink: impl FnMut(TaskEvent) + Send + 'static,
) -> Result<TaskHandle, String> {
    spawn_with_stdout_limit(place, spec, MAX_LINE_BYTES, sink)
}

/// Runs a task with a stdout record limit clamped to the supported range.
/// Larger records reduce the number of queued lines to bound retained output.
/// Truncated records are flagged and reading resumes at the next line.
pub fn spawn_with_stdout_limit(
    place: &Place,
    spec: &ProcessSpec,
    stdout_limit: usize,
    mut sink: impl FnMut(TaskEvent) + Send + 'static,
) -> Result<TaskHandle, String> {
    let stdout_limit = stdout_limit.clamp(MAX_LINE_BYTES, MAX_STDOUT_RECORD_BYTES);
    let batch_lines = BATCH_LINES * MAX_LINE_BYTES / stdout_limit;
    let started = Instant::now();
    // From here on, any early return drops the group, which kills and reaps.
    let (group, stdout, stderr) = Group::start(place, spec)?;
    let shared = Arc::new(Shared {
        group: Arc::clone(&group),
        cancelled: AtomicBool::new(false),
        exit: Mutex::new(None),
        changed: Condvar::new(),
        finished: AtomicBool::new(false),
    });
    let fail = |what: &str, error: std::io::Error| {
        group.finish();
        format!(
            "cannot start a {what} thread for `{}`: {error}",
            spec.program
        )
    };

    let (lines, incoming) = mpsc::sync_channel::<OutputLine>(batch_lines * 2);
    start_reader(stdout, Stream::Stdout, stdout_limit, lines.clone())
        .map_err(|error| fail("reader", error))?;
    if let Some(stderr) = stderr {
        start_reader(stderr, Stream::Stderr, MAX_LINE_BYTES, lines)
            .map_err(|error| fail("reader", error))?;
    }

    let waiter_shared = Arc::clone(&shared);
    thread::Builder::new()
        .name("task-wait".into())
        .spawn(move || {
            // `None` only if the leader was reaped because starting failed.
            if let Some(exit) = waiter_shared.group.exit(true) {
                *waiter_shared
                    .exit
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(exit);
                waiter_shared.changed.notify_all();
            }
        })
        .map_err(|error| fail("waiter", error))?;

    let runner_shared = Arc::clone(&shared);
    thread::Builder::new()
        .name("task-output".into())
        .spawn(move || {
            let pending = Arc::new(Pending::default());
            let mut batch = Vec::new();
            let mut oldest: Option<Instant> = None;
            // How long this has waited for lines since the exit, and how often.
            let (mut waited, mut late) = (Duration::ZERO, 0);
            while waited < EXIT_GRACE && late <= MOST_LATE_LINES {
                let asked = runner_shared.exit().map(|_| Instant::now());
                let line = incoming.recv_timeout(BATCH_INTERVAL);
                if let Some(asked) = asked {
                    waited += asked.elapsed().min(BATCH_INTERVAL);
                    late += 1;
                }
                match line {
                    Ok(line) => {
                        oldest.get_or_insert_with(Instant::now);
                        batch.push(line);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                let due = oldest.is_some_and(|at| at.elapsed() >= BATCH_INTERVAL);
                if batch.len() >= batch_lines || (due && !batch.is_empty()) {
                    let credit = pending.acquire();
                    sink(TaskEvent::Output(Batch {
                        lines: std::mem::take(&mut batch),
                        _credit: credit,
                    }));
                    oldest = None;
                }
            }
            if !batch.is_empty() {
                let credit = pending.acquire();
                sink(TaskEvent::Output(Batch {
                    lines: batch,
                    _credit: credit,
                }));
            }
            // The pipes are closed or past their grace; the leader may still
            // run if it closed its output early.
            let exit = {
                let mut exit = runner_shared
                    .exit
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                while exit.is_none() {
                    exit = runner_shared
                        .changed
                        .wait(exit)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                exit.expect("checked above")
            };
            runner_shared.group.finish();
            let outcome = outcome(exit, runner_shared.cancelled.load(Ordering::SeqCst));
            runner_shared.mark_finished();
            sink(TaskEvent::Finished {
                outcome,
                duration: exit.at.saturating_duration_since(started),
            });
        })
        .map_err(|error| fail("runner", error))?;
    Ok(TaskHandle { shared })
}

/// Longest that [`follow`] waits for a line before it asks whether to go on.
const FOLLOW_PAUSE: Duration = Duration::from_millis(50);

/// Runs a tool until it ends and hands each line to `read` on this thread as it
/// comes. `read` also gets `None` now and then while there is no line. When it
/// returns false, the tool is stopped with all that it started.
///
/// Returns how the tool ended, which is [`TaskOutcome::Cancelled`] if it was
/// stopped. Fails if it cannot start.
pub fn follow(
    place: &Place,
    spec: &ProcessSpec,
    stdout_limit: usize,
    mut read: impl FnMut(Option<&OutputLine>) -> bool,
) -> Result<TaskOutcome, String> {
    let (sender, events) = mpsc::channel();
    let tool = spawn_with_stdout_limit(place, spec, stdout_limit, move |event| {
        let _ = sender.send(event);
    })?;
    loop {
        let goes_on = match events.recv_timeout(FOLLOW_PAUSE) {
            Ok(TaskEvent::Output(batch)) => batch.lines.iter().all(|line| read(Some(line))),
            Ok(TaskEvent::Finished { outcome, .. }) => return Ok(outcome),
            Err(_) => read(None),
        };
        if !goes_on {
            drop(tool);
            // The rest comes until nothing runs any more.
            events.into_iter().for_each(drop);
            return Ok(TaskOutcome::Cancelled);
        }
    }
}

fn start_reader(
    pipe: impl Read + Send + 'static,
    stream: Stream,
    limit: usize,
    lines: SyncSender<OutputLine>,
) -> std::io::Result<()> {
    thread::Builder::new()
        .name("task-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut codes = EscapeCodes::default();
            while let Ok(Some(line)) = read_line(&mut reader, &mut codes, stream, limit) {
                // Blocks while the runner is behind: backpressure.
                if lines.send(line).is_err() {
                    break;
                }
            }
        })
        .map(drop)
}

fn read_line(
    reader: &mut impl BufRead,
    codes: &mut EscapeCodes,
    stream: Stream,
    limit: usize,
) -> std::io::Result<Option<OutputLine>> {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut any = false;
    loop {
        let buffer = match reader.fill_buf() {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if buffer.is_empty() {
            break;
        }
        any = true;
        let (chunk, ends) = match buffer.iter().position(|&byte| byte == b'\n') {
            Some(at) => (&buffer[..at], Some(at + 1)),
            None => (buffer, None),
        };
        let room = limit.saturating_sub(kept.len());
        if chunk.len() > room {
            truncated = true;
        }
        kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
        let consumed = ends.unwrap_or(buffer.len());
        reader.consume(consumed);
        if ends.is_some() {
            break;
        }
    }
    if !any {
        return Ok(None);
    }
    let line = codes.read(&String::from_utf8_lossy(&kept));
    Ok(Some(OutputLine {
        stream,
        text: line.text,
        styles: line.styles,
        truncated,
    }))
}

/// What a finished [`capture`] produced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Captured {
    /// Everything the tool wrote to standard output.
    pub stdout: String,
    /// Everything the tool wrote to standard error.
    pub stderr: String,
    /// How the tool ended.
    pub outcome: TaskOutcome,
}

/// Runs `spec` to completion and returns everything it printed, without a
/// line length limit. Blocks the calling thread, so call it from a worker.
///
/// One deadline, `timeout`, covers the whole run: the leader's exit and
/// reading both pipes to their end. If the leader exits but a process in its
/// group keeps a pipe open, that process is killed [`EXIT_GRACE`] after the
/// exit and the output read so far is used. Fails if the tool cannot start,
/// if either stream exceeds `max_bytes`, or if the deadline passes; in every
/// case the group is killed and the leader reaped before returning.
pub fn capture(
    place: &Place,
    spec: &ProcessSpec,
    max_bytes: usize,
    timeout: Duration,
) -> Result<Captured, String> {
    capture_with_cancel(place, spec, max_bytes, timeout, &Cancellation::default())
}

/// Captures output with the same bounds as `capture`, stopping on cancellation.
/// Cancellation kills the owned process group and reaps its leader.
pub fn capture_with_cancel(
    place: &Place,
    spec: &ProcessSpec,
    max_bytes: usize,
    timeout: Duration,
    cancellation: &Cancellation,
) -> Result<Captured, String> {
    let captured = capture_bytes(place, spec, max_bytes, timeout, cancellation)?;
    Ok(Captured {
        stdout: String::from_utf8_lossy(&captured.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&captured.stderr).into_owned(),
        outcome: captured.outcome,
    })
}

/// Process output retained byte for byte, including invalid UTF-8 and trailing newlines.
pub struct CapturedBytes {
    /// The raw bytes written to standard output.
    pub stdout: Vec<u8>,
    /// The raw bytes written to standard error.
    pub stderr: Vec<u8>,
    /// How the tool ended.
    pub outcome: TaskOutcome,
}

/// Captures bytes using the same limits and cleanup as [`capture_with_cancel`].
pub fn capture_bytes(
    place: &Place,
    spec: &ProcessSpec,
    max_bytes: usize,
    timeout: Duration,
    cancellation: &Cancellation,
) -> Result<CapturedBytes, String> {
    if cancellation.is_cancelled() {
        return Err("capture cancelled".into());
    }
    let deadline = Instant::now() + timeout;
    let (group, stdout, stderr) = Group::start(place, spec)?;
    let (sender, results) = mpsc::channel::<(Stream, std::io::Result<Vec<u8>>)>();
    let limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    // A merged standard error has nothing of its own to collect.
    let mut collected: [Option<Vec<u8>>; 2] = [None, stderr.is_none().then(Vec::new)];
    let mut pipes: Vec<(Stream, Box<dyn Read + Send>)> = vec![(Stream::Stdout, stdout)];
    if let Some(stderr) = stderr {
        pipes.push((Stream::Stderr, Box::new(stderr)));
    }
    for (stream, pipe) in pipes {
        let sender = sender.clone();
        thread::Builder::new()
            .name("capture-reader".into())
            .spawn(move || {
                let mut bytes = Vec::new();
                let result = pipe.take(limit).read_to_end(&mut bytes).map(|_| bytes);
                let _ = sender.send((stream, result));
            })
            .map_err(|error| format!("cannot start a reader thread: {error}"))?;
    }
    drop(sender);

    let timed_out = || {
        format!(
            "`{}` did not finish within {timeout:?} and was stopped",
            spec.command_line()
        )
    };
    let mut exit: Option<Exit> = None;
    let mut killed_leftovers = false;
    while collected.iter().any(Option::is_none) || exit.is_none() {
        if cancellation.is_cancelled() {
            return Err("capture cancelled".into());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(timed_out());
        }
        if exit.is_none() {
            exit = group.exit(false);
        }
        if let Some(exit) = exit
            && !killed_leftovers
            && exit.at.elapsed() >= EXIT_GRACE
        {
            // The leader is gone; whatever still holds a pipe is stopped so
            // that reading ends.
            group.signal(Signal::KILL);
            killed_leftovers = true;
        }
        if collected.iter().all(Option::is_some) {
            // Both pipes closed; only the leader's exit is missing.
            thread::sleep(Duration::from_millis(5).min(deadline - now));
            continue;
        }
        match results.recv_timeout(Duration::from_millis(20).min(deadline - now)) {
            Ok((stream, result)) => {
                let name = match stream {
                    Stream::Stdout => "stdout",
                    Stream::Stderr => "stderr",
                };
                let bytes = result.map_err(|error| format!("reading {name} failed: {error}"))?;
                if bytes.len() > max_bytes {
                    return Err(format!(
                        "`{}` printed more than {max_bytes} bytes on {name}",
                        spec.command_line()
                    ));
                }
                collected[usize::from(stream == Stream::Stderr)] = Some(bytes);
            }
            Err(RecvTimeoutError::Timeout) => {}
            // A reader ended without reporting; nothing more will arrive.
            Err(RecvTimeoutError::Disconnected) => return Err(timed_out()),
        }
    }
    group.finish();
    let [stdout, stderr] = collected.map(Option::unwrap_or_default);
    Ok(CapturedBytes {
        stdout,
        stderr,
        outcome: outcome(exit.expect("the loop waits for the exit"), false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::Works;

    fn here() -> Place {
        Place::this_computer(Works::default())
    }

    /// Whether `pid` is a process that has not exited, judged by `/proc`.
    fn running(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(") ")
                .is_some_and(|(_, rest)| !rest.starts_with('Z') && !rest.starts_with('X'))
        })
    }

    fn wait_gone(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while running(pid) {
            assert!(Instant::now() < deadline, "process {pid} is still running");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_process_answers_on_its_output_and_reports_its_exit() {
        use std::io::Write as _;
        let directory = tempfile::tempdir().unwrap();
        let spec = ProcessSpec::new("/bin/sh", directory.path())
            .args(["-c", "read line; echo \"got $line\"; exit 4"]);
        let (process, mut stdin, stdout) = Process::start(&here(), &spec).unwrap();
        assert_eq!(
            process.wait(Duration::from_millis(20)),
            None,
            "still reading"
        );
        stdin.write_all(b"ping\n").unwrap();
        let mut answer = String::new();
        BufReader::new(stdout).read_line(&mut answer).unwrap();
        assert_eq!(answer, "got ping\n");
        assert_eq!(
            process.wait(Duration::from_secs(5)),
            Some(TaskOutcome::Exited(4))
        );
        let pid = process.pid();
        assert!(
            std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "not reaped yet"
        );
        process.kill();
        assert_eq!(process.wait(Duration::from_secs(5)), None, "already killed");
        process.kill();
    }

    #[test]
    fn a_process_keeps_only_the_last_lines_of_error_output() {
        let directory = tempfile::tempdir().unwrap();
        let spec = ProcessSpec::new("/bin/sh", directory.path()).args([
            "-c",
            "i=1; while [ $i -le 30 ]; do echo line$i >&2; i=$((i+1)); done",
        ]);
        let (process, _stdin, _stdout) = Process::start(&here(), &spec).unwrap();
        assert_eq!(
            process.wait(Duration::from_secs(5)),
            Some(TaskOutcome::Exited(0))
        );
        let tail = process.stderr_tail(Duration::from_secs(30));
        assert_eq!(tail.len(), STDERR_TAIL_LINES);
        assert_eq!(tail[0], "line11");
        assert_eq!(tail[STDERR_TAIL_LINES - 1], "line30");
    }

    #[test]
    fn the_error_output_reader_retries_an_interrupted_read_mid_line() {
        struct InterruptedPipe {
            chunks: std::array::IntoIter<std::io::Result<&'static [u8]>, 3>,
        }

        impl Read for InterruptedPipe {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                self.chunks.next().unwrap_or(Ok(&[]))?.read(buffer)
            }
        }

        let tail = ErrorTail::default();
        let pipe = InterruptedPipe {
            chunks: [
                Ok(&b"earlier message\nfinal "[..]),
                Err(std::io::ErrorKind::Interrupted.into()),
                Ok(&b"diagnostic"[..]),
            ]
            .into_iter(),
        };
        let mut heard = Vec::new();
        tail.fill(pipe, |line| heard.push(line.to_owned()));
        let read = tail.read();
        assert!(read.1);
        assert_eq!(read.0, ["earlier message", "final diagnostic"]);
        assert_eq!(heard, ["earlier message", "final diagnostic"]);
    }

    #[test]
    fn the_error_output_tail_waits_a_limited_time_for_the_output_to_end() {
        let directory = tempfile::tempdir().unwrap();
        // A writer outside the process group outlives the kill and holds the
        // error output until it is released (or gives up after a while).
        let script = "echo early >&2
            setsid sh -c 'touch left; n=0
                while [ ! -e release ] && [ $n -lt 6000 ]; do sleep 0.01; n=$((n+1)); done
                echo late >&2' &
            while [ ! -e left ]; do sleep 0.01; done";
        let spec = ProcessSpec::new("/bin/sh", directory.path()).args(["-c", script]);
        let (process, _stdin, _stdout) = Process::start(&here(), &spec).unwrap();
        assert_eq!(
            process.wait(Duration::from_secs(30)),
            Some(TaskOutcome::Exited(0))
        );
        process.kill();
        let held = process.stderr_tail(Duration::from_millis(50));
        assert!(!held.contains(&"late".to_owned()), "{held:?}");
        std::fs::write(directory.path().join("release"), "").unwrap();
        assert_eq!(
            process.stderr_tail(Duration::from_secs(30)),
            ["early", "late"]
        );
    }

    #[test]
    fn killing_a_process_stops_its_whole_group_and_dropping_does_too() {
        let directory = tempfile::tempdir().unwrap();
        let start = |name: &str| {
            let pid_file = directory.path().join(name);
            let spec = ProcessSpec::new("/bin/sh", directory.path()).args([
                "-c",
                &format!("sleep 60 & echo $! > {}; sleep 60", pid_file.display()),
            ]);
            let (process, stdin, stdout) = Process::start(&here(), &spec).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let child: u32 = loop {
                if let Some(pid) = std::fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|text| text.trim().parse().ok())
                {
                    break pid;
                }
                assert!(Instant::now() < deadline, "the child never started");
                thread::sleep(Duration::from_millis(10));
            };
            (process, stdin, stdout, child)
        };
        let (process, _stdin, _stdout, child) = start("killed.pid");
        let leader = process.pid();
        let clone = process.clone();
        process.kill();
        wait_gone(leader);
        wait_gone(child);
        assert_eq!(clone.wait(Duration::ZERO), None);

        let (process, _stdin, _stdout, child) = start("dropped.pid");
        let leader = process.pid();
        drop(process);
        wait_gone(leader);
        wait_gone(child);
    }

    #[test]
    fn what_a_process_leaves_behind_ends_with_it_when_asked() {
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("child.pid");
        // The child keeps the output open after the leader is gone.
        let left = format!("sleep 60 & echo $! > {}", pid_file.display());
        let spec = ProcessSpec::new("/bin/sh", directory.path()).args(["-c", &left]);
        let (process, _stdin, mut stdout) = Process::start(&here(), &spec).unwrap();
        process.end_group_on_exit().unwrap();
        stdout.read_to_end(&mut Vec::new()).unwrap();
        let child = std::fs::read_to_string(&pid_file).unwrap();
        wait_gone(child.trim().parse().unwrap());
        wait_gone(process.pid());

        // Waiting for the exit does not keep a process alive.
        let spec = ProcessSpec::new("sleep", directory.path()).args(["60"]);
        let (process, _stdin, _stdout) = Process::start(&here(), &spec).unwrap();
        process.end_group_on_exit().unwrap();
        let pid = process.pid();
        drop(process);
        wait_gone(pid);
    }

    #[test]
    fn a_place_ends_its_programs_and_starts_no_more() {
        let place = here();
        let directory = tempfile::tempdir().unwrap();
        let (group, leader, child) = group_with_child(&place, directory.path());
        let starting = place.start_program().unwrap();
        assert!(!place.kill_programs(), "one program is just starting");
        wait_gone(child);
        let spec = ProcessSpec::new("true", directory.path());
        let refused = Process::start(&place, &spec).unwrap_err();
        assert_eq!(refused, "cannot start `true`: RetroWork is closing");
        // The one that was starting is not left behind either.
        let late = ProcessSpec::new("sleep", directory.path()).args(["60"]);
        let (late, ..) = Group::launch(&here(), &late, false, None, None).unwrap();
        starting.has_started(&(Arc::clone(&late) as Arc<dyn Program>));
        assert!(late.exit(true).is_some_and(|exit| exit.signal.is_some()));
        assert!(place.kill_programs());
        drop(group);
        wait_gone(leader);
    }

    #[test]
    fn a_process_that_cannot_start_names_its_program() {
        let directory = tempfile::tempdir().unwrap();
        let spec = ProcessSpec::new("/nonexistent/language-server", directory.path());
        let error = Process::start(&here(), &spec).unwrap_err();
        assert!(
            error.contains("cannot start `/nonexistent/language-server`"),
            "{error}"
        );
    }

    /// A group whose leader started a child; returns both pids.
    fn group_with_child(place: &Place, directory: &Path) -> (Arc<Group>, u32, u32) {
        let pid_file = directory.join("child.pid");
        let spec = ProcessSpec::new("/bin/sh", directory).args([
            "-c",
            &format!("sleep 60 & echo $! > {}; sleep 60", pid_file.display()),
        ]);
        let (group, _stdout, _stderr) = Group::start(place, &spec).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let child = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "the child never started");
            thread::sleep(Duration::from_millis(10));
        };
        let leader = group.pid.as_raw_nonzero().get().unsigned_abs();
        (group, leader, child)
    }

    /// Every failed start ends by dropping the group; that must leave nothing
    /// running and nothing unreaped.
    #[test]
    fn dropping_a_group_kills_the_whole_group_and_reaps_the_leader() {
        let directory = tempfile::tempdir().unwrap();
        let (group, leader, child) = group_with_child(&here(), directory.path());
        assert!(running(leader) && running(child));
        drop(group);
        // Reaped: the leader's entry is gone, not left as a zombie.
        assert!(!std::path::Path::new(&format!("/proc/{leader}")).exists());
        wait_gone(child);
    }

    #[test]
    fn finishing_is_idempotent_and_releases_a_waiting_waiter() {
        let directory = tempfile::tempdir().unwrap();
        let (group, leader, child) = group_with_child(&here(), directory.path());
        let waiting = Arc::clone(&group);
        let waiter = thread::spawn(move || waiting.exit(true));
        thread::sleep(Duration::from_millis(50));
        group.finish();
        group.finish();
        // The killed leader is reported; a waiter is never left blocked.
        let exit = waiter.join().unwrap();
        assert!(exit.is_none_or(|exit| exit.signal == Some(9)), "{exit:?}");
        assert!(group.exit(false).is_none(), "the leader was reaped");
        wait_gone(child);
        assert!(!running(leader));
        // Signals after finishing go nowhere, whoever has the pid now.
        group.signal(Signal::KILL);
    }

    #[test]
    fn the_exit_of_a_leader_is_seen_without_reaping_it() {
        let directory = tempfile::tempdir().unwrap();
        let spec = ProcessSpec::new("/bin/sh", directory.path()).args(["-c", "exit 7"]);
        let (group, _stdout, _stderr) = Group::start(&here(), &spec).unwrap();
        let exit = group.exit(true).unwrap();
        assert_eq!((exit.code, exit.signal), (Some(7), None));
        // Still waitable: the pid stays reserved until the group finishes.
        assert_eq!(group.exit(false).map(|exit| exit.code), Some(Some(7)));
        let pid = group.pid.as_raw_nonzero().get();
        assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());
        group.finish();
        assert!(group.exit(false).is_none());
    }

    fn line(text: &str) -> Option<OutputLine> {
        Some(OutputLine {
            stream: Stream::Stdout,
            text: text.into(),
            styles: Vec::new(),
            truncated: false,
        })
    }

    #[test]
    fn lines_are_split_and_cut_at_the_limit() {
        let mut long = vec![b'x'; MAX_LINE_BYTES + 100];
        long.extend_from_slice(b"\nnext\r\nlast");
        let mut reader = BufReader::with_capacity(64, &long[..]);
        let mut codes = EscapeCodes::default();
        let mut read = |reader: &mut dyn BufRead| {
            let mut reader = reader;
            read_line(&mut reader, &mut codes, Stream::Stdout, MAX_LINE_BYTES).unwrap()
        };
        let first = read(&mut reader).unwrap();
        assert_eq!(first.text.len(), MAX_LINE_BYTES);
        assert!(first.truncated);
        assert_eq!(read(&mut reader), line("next"));
        assert_eq!(read(&mut reader), line("last"));
        assert_eq!(read(&mut reader), None);
        let mut invalid = BufReader::new(&[0xff, b'a', b'\n'][..]);
        assert_eq!(read(&mut invalid), line("\u{fffd}a"));
    }

    #[test]
    fn task_keeps_long_stdout_records_and_recovers_after_truncation() {
        let limit = 2 * MAX_LINE_BYTES;
        let temp = tempfile::tempdir().unwrap();
        let script = format!(
            "printf '%*s\\n' {} x {} x; printf 'next\\n'",
            limit,
            limit + 1
        );
        let spec = ProcessSpec::new("sh", temp.path()).args(["-c", &script]);
        let mut lines = Vec::new();
        let outcome = follow(&here(), &spec, limit, |line| {
            lines.extend(line.cloned());
            true
        });
        assert!(outcome.unwrap().succeeded());
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text.len(), limit);
        assert!(!lines[0].truncated);
        assert_eq!(lines[1].text.len(), limit);
        assert!(lines[1].truncated);
        assert_eq!(Some(&lines[2]), line("next").as_ref());
    }

    #[test]
    fn a_followed_tool_stops_when_its_reader_has_enough() {
        let temp = tempfile::tempdir().unwrap();
        let spec = ProcessSpec::new("sh", temp.path()).args(["-c", "echo begun; sleep 60"]);
        let (begun, mut lines) = (Instant::now(), Vec::new());
        let outcome = follow(&here(), &spec, MAX_LINE_BYTES, |line| {
            lines.extend(line.cloned());
            line.is_some() || lines.is_empty()
        });
        assert_eq!(outcome, Ok(TaskOutcome::Cancelled));
        assert_eq!(lines, [line("begun").unwrap()]);
        assert!(begun.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn command_line_quotes_only_what_needs_it() {
        let spec = ProcessSpec::new("cargo", "/tmp").args(["run", "--", "two words", ""]);
        assert_eq!(spec.command_line(), "cargo run -- 'two words' ''");
        let plain = ProcessSpec::new("cargo", "/tmp").args(["--features=a,b", "-j", "50%"]);
        assert_eq!(plain.command_line(), "cargo --features=a,b -j 50%");
    }

    #[test]
    fn a_shell_splits_the_command_line_back_into_the_arguments() {
        let arguments = [
            "two words",
            "it's",
            "say \"hi\"",
            "$HOME",
            "*",
            "",
            "--config=target.\"x86_64-unknown-linux-gnu\".runner=[\"env\",\"-C\",\"/a dir\"]",
            "--features=a,b",
            "a\tb\nc",
            "~/file",
            "NAME=value",
        ];
        let spec = ProcessSpec::new("my tool", "/tmp").args(arguments);
        let mut expected = vec!["my tool".to_owned()];
        expected.extend(arguments.map(str::to_owned));
        assert_eq!(shlex::split(&spec.command_line()), Some(expected));
        assert_eq!(shell_word("a\0b"), "a\0b");
    }

    #[test]
    fn outcome_success_means_exit_code_zero() {
        assert!(TaskOutcome::Exited(0).succeeded());
        assert!(!TaskOutcome::Exited(1).succeeded());
        assert!(!TaskOutcome::Signalled(9).succeeded());
        assert!(!TaskOutcome::Cancelled.succeeded());
    }
}
