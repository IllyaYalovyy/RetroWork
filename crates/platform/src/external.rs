//! Process plugins: code that runs outside the application.
//!
//! **Status: experimental, protocol version 0.** This proves the route for
//! independently built plugins end to end; it is not a stable API and has no
//! installation, signing or permission story yet.
//!
//! The plugin is an executable started on first use. Host and plugin exchange
//! one JSON object per line over the plugin's stdin and stdout:
//!
//! ```text
//! host   -> {"type":"hello","protocol":0}
//! plugin -> {"type":"ready","protocol":0,"plugin":"<module id>"}
//! host   -> {"type":"invoke","request":1,"command":"<command id>","context":{...}}
//! plugin -> {"type":"result","request":1,"effects":[{"type":"output","lines":["..."]}]}
//!        or {"type":"error","request":1,"message":"..."}
//! ```
//!
//! # What the host guarantees
//!
//! - **The window never waits for a plugin.** The process runs in a
//!   [work](PluginProcess), which the window only sends requests to.
//! - **Admission is bounded.** At most one request runs and
//!   [`MAX_QUEUED_REQUESTS`] wait. Further requests fail at once with
//!   [`PluginError::Busy`]; no thread is created per request.
//! - **One deadline covers the whole request**: time spent queued, starting
//!   the process, the handshake, writing the request and waiting for the
//!   reply. A request whose deadline passes while it is queued is never sent.
//! - **Writes cannot hang.** A plugin that stops reading its stdin makes the
//!   write miss the deadline; the process is then killed.
//! - **Plugin output is bounded.** Each line is limited to
//!   [`MAX_MESSAGE_BYTES`], and at most [`READ_BUFFER_MESSAGES`] lines are
//!   buffered; beyond that the plugin blocks on its own stdout. The only
//!   message accepted is the reply to the request in flight: output sent
//!   while no request is running, a reply with another request number, or an
//!   unreadable or oversized line is a protocol violation.
//! - **The process group is stopped on failure.** After a timeout, an exit
//!   or a protocol violation, the host kills the group and reaps the leader.
//!   After the failure is reported, the next request starts a fresh process.
//! - **The group ends with the work**, also when a request is in flight.
//! - A plugin can only produce the effects listed in [`Effect`], and those are
//!   size-limited, so it cannot flood the Output view.
//!
//! # What it does not do yet
//!
//! - Processes that leave the plugin's process group can outlive it.
//! - No cancellation of a running request other than its deadline, no
//!   concurrent requests, no plugin-defined views, no sandbox: a process
//!   plugin runs with the user's privileges.
//! - The plugin's stderr is discarded.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded, never, select};
use retrowork_host::{
    files::Files,
    place::Place,
    task::{Process, ProcessSpec},
    work::{Link, Lost, Told, Work},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    activation::ActivationContext,
    command::{CommandContext, CommandDefinition},
    core::VIEW_OUTPUT,
    host::{Host, Running},
    id::{CommandId, DocumentKind, ModuleId, ViewId},
    model::Tone,
    module::ActivationError,
};

/// Version of the wire protocol described in the module documentation.
pub const PROTOCOL_VERSION: u32 = 0;
/// Largest accepted message from a plugin, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
/// Most output lines one result may add.
pub const MAX_OUTPUT_LINES: usize = 500;
/// Longest accepted output line or status text, in bytes.
pub const MAX_LINE_BYTES: usize = 4096;
/// Most rows of the active document handed to a plugin.
pub const MAX_EXPORTED_ROWS: usize = 5000;
/// Requests that may wait behind the one in flight.
pub const MAX_QUEUED_REQUESTS: usize = 4;
/// Plugin messages buffered before the plugin blocks on its stdout.
pub const READ_BUFFER_MESSAGES: usize = 8;

const UNASKED: &str = "the plugin sent output that was not a reply to a request";

/// What a plugin may ask the host to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Effect {
    /// Append lines to the Output view.
    Output {
        /// The lines to append, without line endings.
        lines: Vec<String>,
    },
    /// Set the status bar text.
    Status {
        /// The new status text.
        text: String,
    },
}

/// Why a request to a process plugin produced no effects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum PluginError {
    #[error("could not start `{program}`: {message}")]
    /// The program could not be started.
    Spawn {
        /// The program that was to be started.
        program: String,
        /// Why starting it failed.
        message: String,
    },
    #[error("too many requests are waiting for this plugin; try again when it has caught up")]
    /// The plugin has too many unanswered requests.
    Busy,
    #[error("no reply within {0:?}; the plugin process was stopped")]
    /// The plugin did not answer in time; holds the time waited.
    Timeout(Duration),
    #[error("the plugin process exited unexpectedly")]
    /// The plugin process ended before it answered.
    Exited,
    #[error("protocol violation: {0}; the plugin process was stopped")]
    /// The plugin sent a message the protocol does not allow; the text says which.
    Protocol(String),
    #[error("the plugin was shut down")]
    /// The plugin was stopped by the host before it answered.
    ShutDown,
    #[error("{0}")]
    /// The plugin reported its own failure; the text is shown to the user.
    Reported(String),
}

impl PluginError {
    /// Whether the process can no longer be trusted to be in step.
    fn is_fatal(&self) -> bool {
        !matches!(self, PluginError::Reported(_) | PluginError::Busy)
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum HostMessage<'a> {
    Hello {
        protocol: u32,
    },
    Invoke {
        request: u64,
        command: &'a str,
        context: &'a Value,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum PluginMessage {
    Ready { protocol: u32, plugin: String },
    Result { request: u64, effects: Vec<Effect> },
    Error { request: u64, message: String },
}

/// Runs the process of a plugin and passes requests to it, one after the other.
/// The process starts with the first request.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginProcess {
    /// The id that the process has to call its own.
    pub plugin: ModuleId,
    /// The executable file.
    pub program: PathBuf,
    /// Limits each request, from when it arrives to the reply.
    pub timeout: Duration,
}

/// Asks a plugin to run a command.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invoke {
    /// Tells the request from the others. The plugin sees it as well.
    pub request: u64,
    /// The command.
    pub command: CommandId,
    /// What the command works on.
    #[serde(with = "retrowork_host::json")]
    pub context: Value,
}

/// What came of a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    /// The number of the request.
    pub request: u64,
    /// What the plugin asks the host to do.
    pub result: Result<Vec<Effect>, PluginError>,
}

impl Work for PluginProcess {
    const NAME: &'static str = "external plugin";
    type Request = Invoke;
    type Event = Reply;
    /// Why the work broke off before the window let go of it.
    type Answer = Option<Lost>;

    fn run(self, place: &Place, link: &Link<Invoke, Reply>) -> Self::Answer {
        let mut queue = Queue {
            link,
            timeout: self.timeout,
            waiting: VecDeque::new(),
        };
        let mut session = None;
        while let Some(job) = queue.next(&self.program, &mut session) {
            let result = self.answer(place, &mut queue, &mut session, &job);
            if result.as_ref().is_err_and(PluginError::is_fatal) {
                session = None;
            }
            let request = job.invoke.request;
            link.tell(Reply { request, result });
        }
        None
    }

    fn lost(lost: Lost) -> Self::Answer {
        Some(lost)
    }
}

impl PluginProcess {
    /// Has one request answered, by a new process if there is none.
    fn answer(
        &self,
        place: &Place,
        queue: &mut Queue<'_>,
        session: &mut Option<Session>,
        job: &Job,
    ) -> Result<Vec<Effect>, PluginError> {
        if remaining(job.deadline).is_zero() {
            // Spent its whole budget waiting; the plugin never sees it.
            return Err(PluginError::Timeout(self.timeout));
        }
        let session = match session {
            Some(session) => session,
            // Kept before the handshake, so that it is known when that fails.
            None => {
                let new = session.insert(self.start(place)?);
                new.shake_hands(&self.plugin, queue, job.deadline)?;
                new
            }
        };
        session.invoke(job, queue)
    }

    /// Starts the process with a thread for each direction.
    fn start(&self, place: &Place) -> Result<Session, PluginError> {
        let failed = |message: String| PluginError::Spawn {
            program: self.program.display().to_string(),
            message,
        };
        let program = (self.program.to_str())
            .ok_or_else(|| failed("its name is not valid Unicode".into()))?;
        let folder = self.program.parent().unwrap_or(Path::new("/"));
        let (process, mut stdin, stdout) =
            Process::start(place, &ProcessSpec::new(program, folder)).map_err(failed)?;
        // From here on, dropping it stops the process.
        let process = Stopping(process);
        process.0.end_group_on_exit().map_err(failed)?;
        let (outgoing, to_write) = bounded::<Vec<u8>>(1);
        let (wrote, written) = bounded(1);
        let (received, incoming) = bounded(READ_BUFFER_MESSAGES);
        let writer = thread::Builder::new()
            .name("plugin input".into())
            .spawn(move || {
                for bytes in to_write {
                    let result = stdin.write_all(&bytes).and_then(|()| stdin.flush());
                    let failed = result.is_err();
                    if wrote.send(result).is_err() || failed {
                        break;
                    }
                }
            });
        let reader = thread::Builder::new()
            .name("plugin output".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                while let Some(message) = read_message(&mut reader).transpose() {
                    let failed = message.is_err();
                    // Waits while nobody takes them, so the plugin does as well.
                    if received.send(message).is_err() || failed {
                        break;
                    }
                }
            });
        (writer.and(reader)).map_err(|error| failed(error.to_string()))?;
        Ok(Session {
            _process: process,
            outgoing,
            written,
            incoming,
        })
    }
}

/// A request with the time by which it has to be answered.
struct Job {
    invoke: Invoke,
    deadline: Instant,
}

/// The requests of the window. They are taken as they come, also while the plugin
/// is busy: their time starts then, and those too many are refused at once.
struct Queue<'a> {
    link: &'a Link<Invoke, Reply>,
    timeout: Duration,
    waiting: VecDeque<Job>,
}

impl Queue<'_> {
    fn take(&mut self, invoke: Invoke) {
        if self.waiting.len() < MAX_QUEUED_REQUESTS {
            let deadline = Instant::now() + self.timeout;
            self.waiting.push_back(Job { invoke, deadline });
        } else {
            self.link.tell(Reply {
                request: invoke.request,
                result: Err(PluginError::Busy),
            });
        }
    }

    /// Waits for the next request. `None` when the window let go of the work. A
    /// process that ends meanwhile, or speaks without being asked, is dropped.
    fn next(&mut self, program: &Path, session: &mut Option<Session>) -> Option<Job> {
        while !self.link.is_over() {
            if let Some(job) = self.waiting.pop_front() {
                return Some(job);
            }
            let no_session = never();
            let incoming = (session.as_ref()).map_or(&no_session, |session| &session.incoming);
            select! {
                recv(self.link.requests()) -> invoke => self.take(invoke.ok()?),
                recv(incoming) -> message => {
                    if message.is_ok() {
                        tracing::warn!(program = %program.display(), "{UNASKED}");
                    }
                    *session = None;
                }
            }
        }
        None
    }

    /// Waits for something from the process.
    fn wait<T>(&mut self, channel: &Receiver<T>, deadline: Instant) -> Result<T, PluginError> {
        loop {
            select! {
                recv(channel) -> value => return value.map_err(|_| PluginError::Exited),
                recv(self.link.requests()) -> invoke => {
                    self.take(invoke.map_err(|_| PluginError::ShutDown)?);
                }
                default(remaining(deadline)) => return Err(PluginError::Timeout(self.timeout)),
            }
        }
    }
}

/// Stops a process, with all that it started, when it is dropped.
struct Stopping(Process);

impl Drop for Stopping {
    fn drop(&mut self) {
        self.0.kill();
    }
}

/// One running plugin process.
struct Session {
    _process: Stopping,
    outgoing: Sender<Vec<u8>>,
    written: Receiver<io::Result<()>>,
    /// Closes when the process writes nothing more.
    incoming: Receiver<io::Result<String>>,
}

impl Session {
    fn send(
        &self,
        message: &HostMessage<'_>,
        queue: &mut Queue<'_>,
        deadline: Instant,
    ) -> Result<(), PluginError> {
        let mut line = serde_json::to_vec(message).expect("host messages serialise");
        line.push(b'\n');
        match self.outgoing.try_send(line) {
            Ok(()) => {}
            // A previous write is still stuck in the pipe.
            Err(TrySendError::Full(_)) => return Err(PluginError::Timeout(queue.timeout)),
            Err(TrySendError::Disconnected(_)) => return Err(PluginError::Exited),
        }
        // A closed pipe means the process is gone.
        (queue.wait(&self.written, deadline)?).map_err(|_| PluginError::Exited)
    }

    fn receive(
        &self,
        queue: &mut Queue<'_>,
        deadline: Instant,
    ) -> Result<PluginMessage, PluginError> {
        match queue.wait(&self.incoming, deadline)? {
            Ok(line) => parse_message(&line),
            Err(error) => Err(PluginError::Protocol(error.to_string())),
        }
    }

    /// Fails if the plugin sent anything while no request was in flight.
    fn expect_silence(&self) -> Result<(), PluginError> {
        match self.incoming.try_recv() {
            Err(TryRecvError::Empty) => Ok(()),
            Err(TryRecvError::Disconnected) => Err(PluginError::Exited),
            Ok(_) => Err(PluginError::Protocol(UNASKED.to_owned())),
        }
    }

    fn shake_hands(
        &self,
        plugin: &ModuleId,
        queue: &mut Queue<'_>,
        deadline: Instant,
    ) -> Result<(), PluginError> {
        let hello = HostMessage::Hello {
            protocol: PROTOCOL_VERSION,
        };
        self.send(&hello, queue, deadline)?;
        match self.receive(queue, deadline)? {
            PluginMessage::Ready {
                protocol,
                plugin: found,
            } if protocol == PROTOCOL_VERSION && found == plugin.as_str() => Ok(()),
            PluginMessage::Ready {
                protocol,
                plugin: found,
            } => Err(PluginError::Protocol(format!(
                "expected plugin `{plugin}` with protocol {PROTOCOL_VERSION}, got `{found}` with protocol {protocol}"
            ))),
            other => Err(PluginError::Protocol(format!(
                "expected `ready`, got {other:?}"
            ))),
        }
    }

    fn invoke(&self, job: &Job, queue: &mut Queue<'_>) -> Result<Vec<Effect>, PluginError> {
        self.expect_silence()?;
        let number = job.invoke.request;
        let invoke = HostMessage::Invoke {
            request: number,
            command: job.invoke.command.as_str(),
            context: &job.invoke.context,
        };
        self.send(&invoke, queue, job.deadline)?;
        match self.receive(queue, job.deadline)? {
            PluginMessage::Result { request, effects } if request == number => {
                validate_effects(&effects)?;
                Ok(effects)
            }
            PluginMessage::Error { request, message } if request == number => {
                Err(PluginError::Reported(truncate(&message, MAX_LINE_BYTES)))
            }
            other => Err(PluginError::Protocol(format!(
                "expected a reply to request {number}, got {}",
                truncate(&format!("{other:?}"), 200)
            ))),
        }
    }
}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn parse_message(line: &str) -> Result<PluginMessage, PluginError> {
    serde_json::from_str(line).map_err(|error| {
        PluginError::Protocol(format!(
            "unreadable message `{}`: {error}",
            truncate(line.trim_end(), 120)
        ))
    })
}

type Done = Box<dyn FnOnce(Result<Vec<Effect>, PluginError>, &mut CommandContext<'_>)>;

/// Starts a plugin's process when a command first needs it, and hands each reply
/// to the command that asked.
pub(crate) struct ProcessHost {
    host: Host,
    process: PluginProcess,
    running: RefCell<Option<Running<Invoke>>>,
    asked: RefCell<HashMap<u64, Done>>,
    next_request: Cell<u64>,
}

impl ProcessHost {
    pub(crate) fn new(host: Host, process: PluginProcess) -> Self {
        Self {
            host,
            process,
            running: RefCell::default(),
            asked: RefCell::default(),
            next_request: Cell::new(1),
        }
    }

    /// Sends a request. `done` is called later, unless the application exits before.
    fn submit(self: &Rc<Self>, command: CommandId, context: Value, done: Done) {
        let request = self.next_request.replace(self.next_request.get() + 1);
        self.asked.borrow_mut().insert(request, done);
        let mut running = self.running.borrow_mut();
        let process = running.get_or_insert_with(|| {
            let host = Rc::downgrade(self);
            self.host.start(self.process.clone(), move |told, cx| {
                if let Some(host) = host.upgrade() {
                    host.told(told, cx);
                }
            })
        });
        process.send(Invoke {
            request,
            command,
            context,
        });
    }

    fn told(&self, told: Told<Reply, Option<Lost>>, cx: &mut CommandContext<'_>) {
        match told {
            Told::Event(Reply { request, result }) => {
                let done = self.asked.borrow_mut().remove(&request);
                if let Some(done) = done {
                    done(result, cx);
                }
            }
            Told::Ended(lost) => {
                self.running.take();
                let error = lost.map_or(PluginError::ShutDown, |lost| {
                    PluginError::Reported(lost.to_string())
                });
                for (_, done) in self.asked.take() {
                    done(Err(error.clone()), cx);
                }
            }
        }
    }
}

/// Reads one line of at most [`MAX_MESSAGE_BYTES`]. `Ok(None)` is end of input.
fn read_message(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let limit = MAX_MESSAGE_BYTES as u64 + 1;
    if reader.take(limit).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') && line.len() as u64 >= limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message is longer than {MAX_MESSAGE_BYTES} bytes"),
        ));
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "message is not UTF-8"))
}

fn validate_effects(effects: &[Effect]) -> Result<(), PluginError> {
    let mut total_lines = 0;
    for effect in effects {
        match effect {
            Effect::Output { lines } => {
                total_lines += lines.len();
                if total_lines > MAX_OUTPUT_LINES {
                    return Err(PluginError::Protocol(format!(
                        "more than {MAX_OUTPUT_LINES} output lines in one result"
                    )));
                }
                if lines.iter().any(|line| line.len() > MAX_LINE_BYTES) {
                    return Err(PluginError::Protocol(format!(
                        "an output line is longer than {MAX_LINE_BYTES} bytes"
                    )));
                }
            }
            Effect::Status { text } if text.len() > MAX_LINE_BYTES => {
                return Err(PluginError::Protocol(format!(
                    "status text is longer than {MAX_LINE_BYTES} bytes"
                )));
            }
            Effect::Status { .. } => {}
        }
    }
    Ok(())
}

fn truncate(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Finds the executable a process package names.
pub(crate) fn find_program(
    files: &Files,
    package_dir: &Path,
    command: &str,
) -> Result<PathBuf, String> {
    let direct = Path::new(command);
    if direct.is_absolute() {
        return files
            .is_file(direct)
            .then(|| direct.to_owned())
            .ok_or_else(|| format!("executable `{command}` does not exist"));
    }
    let in_package = package_dir.join(command);
    if files.is_file(&in_package) {
        return Ok(in_package);
    }
    let beside_host = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|parent| parent.join(command)));
    match beside_host {
        Some(path) if files.is_file(&path) => Ok(path),
        _ => Err(format!(
            "executable `{command}` was not found in {} or next to the application",
            package_dir.display()
        )),
    }
}

/// An optional active document kind required by a process command.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequiredDocument {
    kind: DocumentKind,
    reason: String,
}

/// Registers `command` so that invoking it asks the plugin behind `host`.
pub(crate) fn register_command(
    cx: &mut ActivationContext<'_>,
    host: &Rc<ProcessHost>,
    command: &CommandId,
    title: &str,
    required: Option<RequiredDocument>,
) -> Result<(), ActivationError> {
    let host = Rc::clone(host);
    let plugin = cx.module().clone();
    let id = command.clone();
    let title = title.to_owned();
    let mut definition = CommandDefinition::new(command.clone(), title.clone(), move |cx| {
        let document = cx.shell.active_document().map(|document| {
            json!({
                "kind": document.kind.as_str(),
                "resource": document.resource,
                "title": document.title,
                "data": document.provider.export(MAX_EXPORTED_ROWS),
            })
        });
        cx.shell.set_status(format!("Running {title}…"));
        cx.shell
            .trace_mut()
            .record("plugin.invoked", format!("{plugin} {id}"));
        let (plugin, title) = (plugin.clone(), title.clone());
        let done = move |result, cx: &mut CommandContext<'_>| match result {
            Ok(effects) => {
                for effect in effects {
                    match effect {
                        Effect::Output { lines } => {
                            for line in lines {
                                cx.shell.output().append(line, Tone::Normal);
                            }
                            cx.shell.show_view(ViewId::literal(VIEW_OUTPUT));
                        }
                        Effect::Status { text } => cx.shell.set_status(text),
                    }
                }
                (cx.shell.trace_mut()).record("plugin.completed", plugin.as_str());
            }
            Err(error) => {
                let message = format!("{title} failed (plugin `{plugin}`): {error}");
                cx.shell.trace_mut().record("plugin.failed", &message);
                cx.shell.show_view(ViewId::literal(VIEW_OUTPUT));
                cx.shell.report_failure(message);
            }
        };
        host.submit(id.clone(), json!({ "document": document }), Box::new(done));
        Ok(())
    });
    if let Some(required) = required {
        definition = definition.available_when(move |shell, _, _| {
            if shell
                .active_document()
                .is_some_and(|doc| doc.kind == required.kind)
            {
                Ok(())
            } else {
                Err(required.reason.clone())
            }
        });
    }
    cx.register_command(definition)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_read_line_by_line_and_bounded() {
        let mut input = io::Cursor::new(b"{\"a\":1}\nlast".to_vec());
        assert_eq!(
            read_message(&mut input).unwrap().as_deref(),
            Some("{\"a\":1}\n")
        );
        assert_eq!(read_message(&mut input).unwrap().as_deref(), Some("last"));
        assert_eq!(read_message(&mut input).unwrap(), None);

        let mut exact = vec![b'x'; MAX_MESSAGE_BYTES - 1];
        exact.push(b'\n');
        assert!(read_message(&mut io::Cursor::new(exact)).unwrap().is_some());

        let oversized = vec![b'x'; MAX_MESSAGE_BYTES + 10];
        let error = read_message(&mut io::Cursor::new(oversized)).unwrap_err();
        assert!(error.to_string().contains("longer than"));

        let error = read_message(&mut io::Cursor::new(vec![0xff, b'\n'])).unwrap_err();
        assert!(error.to_string().contains("UTF-8"));
    }

    #[test]
    fn effects_are_limited_in_count_and_size() {
        let ok = [
            Effect::Output {
                lines: vec!["x".repeat(MAX_LINE_BYTES); MAX_OUTPUT_LINES],
            },
            Effect::Status {
                text: "done".into(),
            },
        ];
        assert_eq!(validate_effects(&ok), Ok(()));

        let too_many = [
            Effect::Output {
                lines: vec![String::new(); MAX_OUTPUT_LINES],
            },
            Effect::Output {
                lines: vec![String::new()],
            },
        ];
        assert!(matches!(
            validate_effects(&too_many),
            Err(PluginError::Protocol(message)) if message.contains("output lines")
        ));
        let too_long = [Effect::Output {
            lines: vec!["x".repeat(MAX_LINE_BYTES + 1)],
        }];
        assert!(validate_effects(&too_long).is_err());
        let long_status = [Effect::Status {
            text: "x".repeat(MAX_LINE_BYTES + 1),
        }];
        assert!(validate_effects(&long_status).is_err());
    }

    #[test]
    fn unknown_effects_and_fields_are_rejected() {
        assert!(parse_message(r#"{"type":"result","request":1,"effects":[]}"#).is_ok());
        for rejected in [
            r#"{"type":"result","request":1,"effects":[{"type":"open-url","url":"x"}]}"#,
            r#"{"type":"result","request":1,"effects":[],"extra":true}"#,
            r#"{"type":"shutdown-host"}"#,
            "not json",
        ] {
            assert!(
                matches!(parse_message(rejected), Err(PluginError::Protocol(_))),
                "{rejected}"
            );
        }
    }

    #[test]
    fn truncation_respects_character_boundaries() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("héllo", 2), "h…");
        assert_eq!(truncate("héllo", 3), "hé…");
    }
}
