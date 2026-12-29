//! One language server process, which runs beside the files of a project.
//!
//! The window queues messages for it and learns what the server said through
//! [`Event`]s. All that touches the pipes is done where the server runs.

use std::{
    cell::Cell,
    collections::HashMap,
    io::{self, BufRead, BufReader, BufWriter},
    iter,
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded, never, select, unbounded};
use lsp_server::{ErrorCode, Message, Notification, RequestId, Response};
use lsp_types::{
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    MessageType, ProgressParams, PublishDiagnosticsParams, ShowMessageParams,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem, Uri,
    VersionedTextDocumentIdentifier,
    notification::{
        DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Exit, LogMessage,
        LogTrace, Notification as _, Progress, PublishDiagnostics, ShowMessage,
    },
    request::{Request as _, Shutdown, WorkDoneProgressCreate},
};
use retrowork_host::{
    place::Place,
    task::{Process, ProcessSpec, STDERR_TAIL_LINES, TaskOutcome},
    work::{Link, Lost, Never, Told, Work},
};
use retrowork_platform::{
    CommandContext, EditorText,
    changes::TextChange,
    host::{Host, Running},
};
use ropey::Rope;
use serde::{Deserialize, Serialize};

/// Messages that a server has not read yet. A full queue refuses more, so a
/// server that stops reading cannot make the application grow without bound.
pub(crate) const QUEUE_CAPACITY: usize = 64;
/// The window hears of messages that were written when there are so many. Hearing of each
/// one would wake it as often as the user types.
const WRITTEN: usize = QUEUE_CAPACITY / 4;

/// How long a stopping server may take to exit before its process group is
/// killed.
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(2);

/// A message for the server. Document text travels as a snapshot and is
/// copied into the message where the server runs, so the window's thread never
/// serializes a whole file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Outgoing {
    Batch(Vec<Outgoing>),
    Message(#[serde(with = "retrowork_host::json")] Message),
    Open {
        uri: Uri,
        language: String,
        version: i32,
        text: EditorText,
    },
    /// What is different from the text that was sent before.
    Change {
        uri: Uri,
        version: i32,
        change: TextChange,
    },
    Close {
        uri: Uri,
    },
}

/// The texts that a server has open. The server gets a changed text as a whole, which not
/// every server could do without.
type OpenTexts = HashMap<String, Rope>;

impl Outgoing {
    fn write(self, stdin: &mut impl io::Write, texts: &mut OpenTexts) -> io::Result<()> {
        let message = match self {
            Self::Batch(messages) => {
                for message in messages {
                    message.write(stdin, texts)?;
                }
                return Ok(());
            }
            Self::Message(message) => message,
            Self::Open {
                uri,
                language,
                version,
                text: EditorText(text),
            } => {
                let params = DidOpenTextDocumentParams {
                    text_document: TextDocumentItem {
                        uri: uri.clone(),
                        language_id: language,
                        version,
                        text: text.to_string(),
                    },
                };
                texts.insert(uri.to_string(), text);
                Notification::new(DidOpenTextDocument::METHOD.into(), params).into()
            }
            Self::Change {
                uri,
                version,
                change,
            } => {
                let misfit = || io::Error::other("a change does not fit the text");
                let text = texts.get_mut(uri.as_str()).ok_or_else(misfit)?;
                if !change.apply(text) {
                    return Err(misfit());
                }
                let params = DidChangeTextDocumentParams {
                    text_document: VersionedTextDocumentIdentifier { uri, version },
                    content_changes: vec![TextDocumentContentChangeEvent {
                        range: None,
                        range_length: None,
                        text: text.to_string(),
                    }],
                };
                Notification::new(DidChangeTextDocument::METHOD.into(), params).into()
            }
            Self::Close { uri } => {
                texts.remove(uri.as_str());
                let params = DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier { uri },
                };
                Notification::new(DidCloseTextDocument::METHOD.into(), params).into()
            }
        };
        #[derive(serde::Serialize)]
        struct JsonRpcMessage {
            jsonrpc: &'static str,
            #[serde(flatten)]
            message: Message,
        }
        retrowork_platform::framing::write(
            stdin,
            &JsonRpcMessage {
                jsonrpc: "2.0",
                message,
            },
        )
    }
}

/// What a server says, as far as the window uses it.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Event {
    /// The server answered a request.
    Response(#[serde(with = "retrowork_host::json")] Response),
    /// The server asked to show a warning or an error to the user.
    Message { error: bool, text: String },
    /// The server published the diagnostics of a document.
    Diagnostics(#[serde(with = "retrowork_host::json")] PublishDiagnosticsParams),
    /// A work-done progress update from the server.
    Progress(ProgressParams),
    /// Rust analysis health and background work state.
    AnalyzerStatus(AnalyzerStatus),
    /// The server invalidated previously returned semantic tokens.
    SemanticRefresh,
    /// A server log or trace message, cut before delivery.
    Trace(String),
    /// Lines of its error output.
    Errors(Vec<String>),
    /// The server got [`WRITTEN`] more messages.
    Written,
}

/// What became of a server.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Ended {
    /// It could not be started.
    NotStarted(String),
    /// The server's output ended and its process group was stopped. The text
    /// says how it ended, with its last error output.
    Exited { reason: String, stderr: Vec<String> },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AnalyzerHealth {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct AnalyzerStatus {
    pub health: AnalyzerHealth,
    pub quiescent: bool,
    pub message: Option<String>,
}

/// Why [`Connection::send`] did not send a message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The server is not reading as fast as messages arrive.
    Full,
    /// The server has ended; [`Ended`] says why.
    Closed,
}

/// Runs a server until its output ends. When the window lets go of it, or asks for its end,
/// it is asked to shut down and to exit, and its process group is killed [`STOP_GRACE`]
/// later at the latest.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RunServer {
    spec: ProcessSpec,
    /// The first message, which gets the id of the process that runs the server.
    #[serde(with = "retrowork_host::json")]
    initialize: lsp_server::Request,
}

/// What the window sends to a server.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Order {
    Send(Outgoing),
    /// Ends the server.
    Stop,
}

impl Work for RunServer {
    const NAME: &'static str = "run a language server";
    type Request = Order;
    type Event = Event;
    type Answer = Ended;

    fn run(self, place: &Place, link: &Link<Order, Event>) -> Ended {
        let Self {
            spec,
            mut initialize,
        } = self;
        let (errors, heard) = bounded(STDERR_TAIL_LINES);
        let oldest = heard.clone();
        let started = Process::start_and_hear(place, &spec, move |line| {
            let mut line = line.to_owned();
            // Only the last ones count when the window does not take them fast enough.
            while let Err(TrySendError::Full(refused)) = errors.try_send(line) {
                line = refused;
                let _ = oldest.try_recv();
            }
        });
        let (process, stdin, stdout) = match started {
            Ok(started) => started,
            Err(reason) => return Ended::NotStarted(reason),
        };
        let input_ended = Mutex::new(None);
        // The window keeps the number of its messages small, and the server that of the
        // replies to it.
        let (messages, queue) = unbounded();
        let (replies, answers) = bounded(QUEUE_CAPACITY);
        // The server ends with the process that it is told here.
        initialize.params["processId"] = std::process::id().into();
        let (is_open, closed) = bounded::<Never>(0);
        thread::scope(|scope| {
            let write = || {
                let written = write_messages(stdin, initialize, &queue, &answers, link);
                if let Err(error) = written {
                    end_input(&process, &input_ended, &error);
                }
            };
            let manage = || manage(&process, link, messages, &heard, &closed);
            let threads: [(_, Box<dyn FnOnce() + Send>); 2] = [
                ("language-server-writer", Box::new(write)),
                ("language-server-orders", Box::new(manage)),
            ];
            for (name, work) in threads {
                let thread = thread::Builder::new().name(name.into());
                if let Err(error) = thread.spawn_scoped(scope, work) {
                    process.kill();
                    let program = &spec.program;
                    let reason = format!("cannot start a thread for `{program}`: {error}");
                    return Ended::NotStarted(reason);
                }
            }
            let stopped = read_messages(BufReader::new(stdout), &replies, link);
            let outcome = process.wait(STOP_GRACE);
            process.kill();
            drop(is_open);
            let input = lock(&input_ended).take();
            // Let the stderr reader drain buffered bytes after exit.
            // A descendant outside the group can still hold the pipe open.
            let stderr = process.stderr_tail(STOP_GRACE);
            Ended::Exited {
                reason: describe_end(stopped, outcome, input, &stderr),
                stderr,
            }
        })
    }

    fn lost(lost: Lost) -> Ended {
        Ended::Exited {
            reason: lost.into(),
            stderr: Vec::new(),
        }
    }
}

/// The window's end of a server.
///
/// Dropping it stops the server like [`Self::stop`], but nobody hears any more what became
/// of it.
pub(crate) struct Connection {
    running: Running<Order>,
    /// How many messages the server may not have read yet.
    unread: Cell<usize>,
}

impl Connection {
    /// Starts `spec` with `initialize` as its first message. `told` hears what the server
    /// says, and at the end what became of it.
    pub(crate) fn start(
        host: &Host,
        spec: ProcessSpec,
        initialize: lsp_server::Request,
        told: impl FnMut(Told<Event, Ended>, &mut CommandContext<'_>) + 'static,
    ) -> Self {
        Self {
            running: host.start(RunServer { spec, initialize }, told),
            unread: Cell::new(0),
        }
    }

    /// Sends `message` without waiting. When it is refused because the queue is full,
    /// [`Event::Written`] follows once the server has caught up.
    pub(crate) fn send(&self, message: Outgoing) -> Result<(), Refused> {
        if self.unread.get() == QUEUE_CAPACITY {
            return Err(Refused::Full);
        }
        if !self.running.send(Order::Send(message)) {
            return Err(Refused::Closed);
        }
        self.unread.set(self.unread.get() + 1);
        Ok(())
    }

    /// Takes note of [`Event::Written`]: there is room for as many messages again.
    pub(crate) fn note_written(&self) {
        self.unread.set(self.unread.get().saturating_sub(WRITTEN));
    }

    /// Asks the server to end and returns at once. Its end is still told.
    pub(crate) fn stop(&self) {
        self.running.send(Order::Stop);
    }
}

/// Follows the window until the server has ended or is to end, and tells what the server
/// writes to its error output.
fn manage(
    process: &Process,
    link: &Link<Order, Event>,
    messages: Sender<Outgoing>,
    errors: &Receiver<String>,
    closed: &Receiver<Never>,
) {
    let mut errors = errors.clone();
    loop {
        select! {
            recv(link.requests()) -> order => match order {
                Ok(Order::Send(message)) => {
                    let _ = messages.send(message);
                }
                Ok(Order::Stop) | Err(_) => break,
            },
            recv(errors) -> line => match line {
                Ok(line) => {
                    let more = errors.try_iter().take(STDERR_TAIL_LINES - 1);
                    link.tell(Event::Errors(iter::once(line).chain(more).collect()));
                }
                Err(_) => errors = never(),
            },
            recv(closed) -> _ => return,
        }
    }
    let shutdown = lsp_server::Request::new(shutdown_id(), Shutdown::METHOD.into(), ());
    let _ = messages.send(Outgoing::Message(shutdown.into()));
    process.wait(STOP_GRACE);
    process.kill();
}

/// Writes `initialize`, then the messages of the window and the answers to the server until
/// the window has no more messages.
fn write_messages(
    input: impl io::Write,
    initialize: lsp_server::Request,
    messages: &Receiver<Outgoing>,
    answers: &Receiver<Message>,
    link: &Link<Order, Event>,
) -> io::Result<()> {
    let mut input = BufWriter::new(input);
    let mut texts = OpenTexts::new();
    Outgoing::Message(initialize.into()).write(&mut input, &mut texts)?;
    let mut answers = answers.clone();
    let mut written = 0;
    loop {
        select! {
            recv(messages) -> message => {
                let Ok(message) = message else {
                    return Ok(());
                };
                message.write(&mut input, &mut texts)?;
                written += 1;
                if written == WRITTEN {
                    written = 0;
                    link.tell(Event::Written);
                }
            }
            recv(answers) -> answer => match answer {
                Ok(answer) => Outgoing::Message(answer).write(&mut input, &mut texts)?,
                Err(_) => answers = never(),
            },
        }
    }
}

/// Stops a server whose input could not be written. A server that is
/// crashing exits within [`STOP_GRACE`] and is described by its exit; one that
/// only closed its input is described by `error`. Killing the group also
/// ends the output, which a descendant may hold open, so the reader always
/// finishes and reports the end once.
fn end_input(process: &Process, ended: &Mutex<Option<String>>, error: &io::Error) {
    let description = match process.wait(STOP_GRACE) {
        Some(outcome) => describe_outcome(&outcome),
        None => format!("closed its input ({error}) and was stopped"),
    };
    // Recorded before the kill, so a reader that finds the server reaped
    // also finds the reason.
    *lock(ended) = Some(description);
    process.kill();
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The id of the `shutdown` request. Text cannot collide with the numbered
/// requests of the client.
fn shutdown_id() -> RequestId {
    RequestId::from("shutdown".to_owned())
}

/// Reads messages until the output ends. Answers supported server requests,
/// sends `exit` once `shutdown` is
/// answered, and passes on other responses and messages meant for the user.
/// Returns why reading stopped early: a malformed message, or a request whose
/// answer did not fit in the queue, since the server would wait for it.
fn read_messages(
    mut output: impl BufRead,
    replies: &Sender<Message>,
    link: &Link<Order, Event>,
) -> Option<String> {
    let deliver = |event| {
        link.tell(event);
    };
    loop {
        match read_message(&mut output) {
            Ok(Some(Message::Response(response))) if response.id == shutdown_id() => {
                let exit = Notification::new(Exit::METHOD.into(), ());
                // Without room for `exit`, the stop deadline ends the server.
                let _ = replies.try_send(exit.into());
            }
            Ok(Some(Message::Response(response))) => deliver(Event::Response(response)),
            Ok(Some(Message::Request(request))) => {
                let method = request.method;
                let response = if method == WorkDoneProgressCreate::METHOD {
                    match serde_json::from_value::<lsp_types::WorkDoneProgressCreateParams>(
                        request.params,
                    ) {
                        Ok(_) => Response::new_ok(request.id, ()),
                        Err(error) => Response::new_err(
                            request.id,
                            ErrorCode::InvalidParams as i32,
                            error.to_string(),
                        ),
                    }
                } else if method == lsp_types::request::SemanticTokensRefresh::METHOD {
                    deliver(Event::SemanticRefresh);
                    Response::new_ok(request.id, ())
                } else {
                    Response::new_err(
                        request.id,
                        ErrorCode::MethodNotFound as i32,
                        format!("`{method}` is not supported by this client"),
                    )
                };
                if replies.try_send(response.into()).is_err() {
                    return Some(format!(
                        "sent a `{method}` request whose answer did not fit in the full queue to it"
                    ));
                }
            }
            Ok(Some(Message::Notification(notification))) => {
                if let Some(event) = notification_event(notification) {
                    deliver(event);
                }
            }
            Ok(None) => return None,
            Err(error) => return Some(format!("sent an invalid message ({error})")),
        }
    }
}

/// The event for a notification the client uses: published diagnostics, or a
/// `window/showMessage` warning or error. Malformed ones are dropped.
fn notification_event(notification: Notification) -> Option<Event> {
    if notification.method == PublishDiagnostics::METHOD {
        let params = notification.extract(PublishDiagnostics::METHOD).ok()?;
        return Some(Event::Diagnostics(params));
    }
    if notification.method == Progress::METHOD {
        let params: ProgressParams = notification.extract(Progress::METHOD).ok()?;
        if matches!(&params.token, lsp_types::NumberOrString::String(token) if token.len() > 512) {
            return None;
        }
        return Some(Event::Progress(params));
    }
    if notification.method == "experimental/serverStatus" {
        let mut status: AnalyzerStatus = notification.extract("experimental/serverStatus").ok()?;
        status.message = status.message.as_deref().map(short_text);
        return Some(Event::AnalyzerStatus(status));
    }
    let trace = match notification.method.as_str() {
        LogTrace::METHOD => {
            notification
                .extract::<lsp_types::LogTraceParams>(LogTrace::METHOD)
                .ok()?
                .message
        }
        LogMessage::METHOD => {
            notification
                .extract::<lsp_types::LogMessageParams>(LogMessage::METHOD)
                .ok()?
                .message
        }
        _ => {
            let params = notification
                .extract::<ShowMessageParams>(ShowMessage::METHOD)
                .ok()?;
            let error = match params.typ {
                MessageType::ERROR => true,
                MessageType::WARNING => false,
                _ => return None,
            };
            return Some(Event::Message {
                error,
                text: short_text(&params.message),
            });
        }
    };
    Some(Event::Trace(short_text(&trace)))
}

/// Display one line of server-supplied text with a fixed size bound.
pub(crate) fn short_text(text: &str) -> String {
    text.chars()
        .take(512)
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// Limits recursive decoding and dropping of owned JSON. Nested symbol
/// arrays and objects use two levels for each source nesting level.
const MAX_LSP_JSON_DEPTH: usize = 256;

pub(crate) fn read_message(input: &mut impl BufRead) -> io::Result<Option<Message>> {
    let Some(body) = retrowork_platform::framing::read_body(input)? else {
        return Ok(None);
    };
    let malformed = |error: serde_json::Error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed message: {error}"),
        )
    };
    if exceeds_json_depth(&body) {
        // Capture an overdeep result as a borrowed JSON range. It can be
        // traversed without constructing recursive values on either thread.
        #[derive(Deserialize)]
        struct Header<'a> {
            id: Option<RequestId>,
            method: Option<String>,
            #[serde(borrow)]
            result: Option<&'a serde_json::value::RawValue>,
        }
        let header: Header<'_> = serde_json::from_slice(&body).map_err(malformed)?;
        let reason = format!("message exceeds {MAX_LSP_JSON_DEPTH} nested JSON containers");
        if let Some(id) = header.id
            && header.method.is_none()
        {
            let response = match header.result.and_then(super::deep_symbols::flatten) {
                Some(symbols) => Response::new_ok(id, symbols),
                None => Response::new_err(id, ErrorCode::InternalError as i32, reason),
            };
            return Ok(Some(response.into()));
        }
        return Err(io::Error::new(io::ErrorKind::InvalidData, reason));
    }
    let mut decoder = serde_json::Deserializer::from_slice(&body);
    decoder.disable_recursion_limit();
    let message = Message::deserialize(&mut decoder).map_err(malformed)?;
    decoder.end().map_err(malformed)?;
    Ok(Some(message))
}

/// Counts containers outside JSON strings; serde validates the syntax.
fn exceeds_json_depth(body: &[u8]) -> bool {
    let mut depth = 0usize;
    let mut quoted = false;
    let mut bytes = body.iter();
    while let Some(&byte) = bytes.next() {
        match byte {
            b'\\' if quoted => {
                bytes.next();
            }
            b'"' => quoted = !quoted,
            b'{' | b'[' if !quoted => {
                depth += 1;
                if depth > MAX_LSP_JSON_DEPTH {
                    return true;
                }
            }
            b'}' | b']' if !quoted => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// Says how a server ended, for an error message. `stopped` is why reading
/// ended early, if it did; `input` is how the writer saw it end, if writing
/// failed and the server was reaped before the reader looked.
fn describe_end(
    stopped: Option<String>,
    outcome: Option<TaskOutcome>,
    input: Option<String>,
    stderr: &[String],
) -> String {
    let mut text = match (stopped, outcome, input) {
        (Some(reason), _, _) => format!("{reason} and was stopped"),
        (None, Some(outcome), _) => describe_outcome(&outcome),
        (None, None, Some(input)) => input,
        (None, None, None) => "closed its output and was stopped".to_owned(),
    };
    if let Some(last) = stderr.iter().rev().find(|line| !line.trim().is_empty()) {
        text.push_str(&format!("; its last error output was: {}", last.trim()));
    }
    text
}

fn describe_outcome(outcome: &TaskOutcome) -> String {
    match outcome {
        TaskOutcome::Exited(code) => format!("exited with status {code}"),
        TaskOutcome::Signalled(signal) => format!("was ended by signal {signal}"),
        TaskOutcome::Cancelled => "was stopped".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use retrowork_host::{Route, work::Works};

    use super::*;

    #[test]
    fn outgoing_messages_include_the_jsonrpc_version_on_the_wire() {
        let request =
            lsp_server::Request::new(1.into(), "initialize".into(), serde_json::json!({}));
        let reply = Response::new_ok(2.into(), serde_json::Value::Null);
        let notification = Notification::new("exit".into(), ());
        let mut bytes = Vec::new();
        Outgoing::Batch(vec![
            Outgoing::Message(request.into()),
            Outgoing::Message(reply.into()),
            Outgoing::Message(notification.into()),
        ])
        .write(&mut bytes, &mut OpenTexts::new())
        .unwrap();
        let mut input = io::Cursor::new(bytes);
        for expected in [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"result":null}),
            serde_json::json!({"jsonrpc":"2.0","method":"exit"}),
        ] {
            assert_eq!(
                retrowork_platform::framing::read(&mut input).unwrap(),
                Some(expected)
            );
        }
        assert!(
            retrowork_platform::framing::read::<serde_json::Value>(&mut input)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_server_gets_the_whole_text_of_a_small_change() {
        let uri: Uri = "file:///one.rs".parse().unwrap();
        let [first, second] = ["fn one() {}", "fn first() {}"].map(Rope::from_str);
        let change = |version| Outgoing::Change {
            uri: uri.clone(),
            version,
            change: TextChange::between(&first, &second),
        };
        let mut texts = OpenTexts::new();
        let mut bytes = Vec::new();
        Outgoing::Batch(vec![
            Outgoing::Open {
                uri: uri.clone(),
                language: "rust".into(),
                version: 1,
                text: first.clone().into(),
            },
            change(2),
            Outgoing::Close { uri: uri.clone() },
        ])
        .write(&mut bytes, &mut texts)
        .unwrap();
        let mut input = io::Cursor::new(bytes);
        let mut next = || -> serde_json::Value {
            let read = retrowork_platform::framing::read(&mut input);
            read.unwrap().expect("a message")
        };
        let opened = next();
        assert_eq!(opened["params"]["textDocument"]["text"], "fn one() {}");
        let changed = &next()["params"];
        assert_eq!(changed["textDocument"]["version"], 2);
        assert_eq!(changed["contentChanges"][0]["text"], "fn first() {}");
        let closed = next();
        assert_eq!(closed["method"], "textDocument/didClose");
        assert_eq!(closed["params"]["textDocument"]["uri"], "file:///one.rs");

        let refused = change(3).write(&mut Vec::new(), &mut texts);
        assert!(refused.is_err(), "the text is not open any more");
    }

    fn read(bytes: &[u8]) -> io::Result<Option<Message>> {
        read_message(&mut io::Cursor::new(bytes))
    }

    fn frame(body: &str) -> Vec<u8> {
        format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
    }

    #[test]
    fn framed_messages_are_read_until_the_stream_ends() {
        let mut bytes = frame(r#"{"jsonrpc":"2.0","id":1,"result":null}"#);
        bytes.extend(b"Content-Type: application/vscode-jsonrpc\r\n");
        bytes.extend(frame(r#"{"jsonrpc":"2.0","method":"exit"}"#));
        let mut input = io::Cursor::new(bytes);
        assert!(matches!(
            read_message(&mut input).unwrap(),
            Some(Message::Response(response)) if response.id == 1.into()
        ));
        assert!(matches!(
            read_message(&mut input).unwrap(),
            Some(Message::Notification(notification)) if notification.method == "exit"
        ));
        assert!(read_message(&mut input).unwrap().is_none());
    }

    /// A reply whose result has `depth` lists in each other.
    fn nested_frame(depth: usize, id: i32) -> Vec<u8> {
        let text = serde_json::json!(r#"\"["#.repeat(256));
        frame(&format!(
            r#"{{"jsonrpc":"2.0","result":{}{text}{},"id":{id}}}"#,
            "[".repeat(depth),
            "]".repeat(depth),
        ))
    }

    #[test]
    fn the_deepest_reply_reaches_the_window_and_a_deeper_one_fails_alone() {
        let folder = tempfile::tempdir().unwrap();
        let replies = folder.path().join("replies");
        let mut bytes = nested_frame(MAX_LSP_JSON_DEPTH - 1, 0);
        bytes.extend(nested_frame(MAX_LSP_JSON_DEPTH, 1));
        bytes.extend(frame(r#"{"jsonrpc":"2.0","id":2,"result":"ok"}"#));
        std::fs::write(&replies, bytes).unwrap();

        let mut works = Works::default();
        works.add::<RunServer>();
        let place = Place::this_computer(works);
        let helper = retrowork_host::Connection::loopback(place.clone(), Duration::ZERO);
        for route in [Route::Here(place), Route::Helper(helper.unwrap())] {
            // It says all replies at once and ends.
            let server = RunServer {
                spec: ProcessSpec::new("cat", folder.path()).args([replies.to_str().unwrap()]),
                initialize: lsp_server::Request::new(0.into(), "initialize".into(), ()),
            };
            let (tell, told) = unbounded();
            let sink = move |news| tell.send(news).is_ok();
            let _running = route.start(server, Arc::new(sink)).unwrap();
            let mut answered = Vec::new();
            loop {
                match told.recv_timeout(Duration::from_secs(20)).unwrap() {
                    Told::Event(Event::Response(reply)) => {
                        answered.push((reply.id, reply.response_result.is_ok()));
                    }
                    Told::Event(_) => {}
                    Told::Ended(Ended::Exited { reason, .. }) => {
                        assert_eq!(reason, "exited with status 0");
                        break;
                    }
                    Told::Ended(ended) => panic!("{ended:?}"),
                }
            }
            let expected = [(0.into(), true), (1.into(), false), (2.into(), true)];
            assert_eq!(answered, expected);
        }
    }

    #[test]
    fn an_overdeep_reply_fails_its_request_without_losing_the_next_frame() {
        let mut bytes = nested_frame(MAX_LSP_JSON_DEPTH - 1, 0);
        bytes.extend(nested_frame(MAX_LSP_JSON_DEPTH, 1));
        bytes.extend(frame(r#"{"jsonrpc":"2.0","id":2,"result":"ok"}"#));
        let mut input = io::Cursor::new(bytes);
        assert!(matches!(
            read_message(&mut input).unwrap(),
            Some(Message::Response(response)) if response.id == 0.into()
                && response.response_result.is_ok()
        ));
        assert!(matches!(
            read_message(&mut input).unwrap(),
            Some(Message::Response(response)) if response.id == 1.into()
                && response.response_result.as_ref().is_err_and(|error| error.message.contains("nested JSON containers"))
        ));
        assert!(matches!(
            read_message(&mut input).unwrap(),
            Some(Message::Response(response)) if response.id == 2.into()
                && response.response_result.as_ref().is_ok_and(|value| value == "ok")
        ));
    }

    #[test]
    fn deeply_nested_symbols_keep_their_wide_branch_and_siblings() {
        let fields = r#""kind":2,"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"selectionRange":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}}"#;
        let ordinary = format!(r#"{{"name":"ordinary",{fields}}}"#);
        let padding = "x".repeat(768);
        let wide_symbol = format!(
            r#"{{"detail":"escaped \" and [{{","name":"{padding}",{fields},"children":null}}"#
        );
        const WIDTH: usize = 420;
        let depth = 132;
        let mut tree = String::new();
        for _ in 0..depth {
            tree.push_str(r#"{"children":["#);
        }
        let wide = [wide_symbol.as_str(); WIDTH].join(",");
        assert!(wide.len() * depth * 2 > retrowork_platform::framing::MAX_MESSAGE_BYTES);
        tree.push_str(&wide);
        for _ in 0..depth {
            tree.push_str(&format!(r#"],"name":"branch",{fields}}}"#));
        }
        let body = format!(r#"{{"jsonrpc":"2.0","id":1,"result":[{ordinary},{tree},{ordinary}]}}"#);
        let Some(Message::Response(response)) = read(&frame(&body)).unwrap() else {
            panic!("expected a document symbols reply")
        };
        let symbols: crate::deep_symbols::FlatDocumentSymbols =
            serde_json::from_value(response.response_result.unwrap()).unwrap();
        let symbols = symbols.flat_document_symbols;
        assert_eq!(symbols.len(), 2 + depth + WIDTH);
        assert_eq!(symbols[0].name, "ordinary");
        assert_eq!(symbols[0].parent, None);
        assert_eq!(symbols[depth].parent, Some(depth - 1));
        assert_eq!(symbols[depth + WIDTH].name, padding);
        assert_eq!(symbols[depth + WIDTH].parent, Some(depth));
        let sibling = symbols.last().unwrap();
        assert_eq!(sibling.name, "ordinary");
        assert_eq!(sibling.parent, None);
    }

    #[test]
    fn malformed_or_oversized_messages_are_errors() {
        let error = |bytes: &[u8]| read(bytes).unwrap_err().to_string();
        assert!(error(b"Content-Length: 2\n\n{}").contains("malformed header"));
        assert!(error(b"Content-Length: two\r\n\r\n").contains("malformed header"));
        assert!(error(b"Length 2\r\n\r\n{}").contains("malformed header"));
        assert!(error(b"Content-Type: json\r\n\r\n{}").contains("no Content-Length"));
        assert!(error(b"Content-Length: 2\r\n").contains("ended inside a message header"));
        assert!(error(&frame("{}")).contains("malformed message"));
        let huge = format!(
            "Content-Length: {}\r\n\r\n",
            retrowork_platform::framing::MAX_MESSAGE_BYTES + 1
        );
        assert!(error(huge.as_bytes()).contains("exceeds the limit"));
        let long = format!("X-Padding: {}\r\n", "x".repeat(2000));
        assert!(error(long.as_bytes()).contains("malformed header"));
        assert_eq!(
            read(b"Content-Length: 10\r\n\r\n{}").unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn only_warnings_errors_and_diagnostics_reach_the_client() {
        let message = |typ: MessageType| {
            notification_event(Notification::new(
                ShowMessage::METHOD.into(),
                ShowMessageParams {
                    typ,
                    message: "text".into(),
                },
            ))
        };
        assert!(matches!(
            message(MessageType::ERROR),
            Some(Event::Message { error: true, .. })
        ));
        assert!(matches!(
            message(MessageType::WARNING),
            Some(Event::Message { error: false, .. })
        ));
        assert!(message(MessageType::INFO).is_none());
        let other = Notification::new("$/progress".into(), ());
        assert!(notification_event(other).is_none());
        let published = Notification::new(
            PublishDiagnostics::METHOD.into(),
            serde_json::json!({ "uri": "file:///a.rs", "version": 2, "diagnostics": [] }),
        );
        assert!(matches!(
            notification_event(published),
            Some(Event::Diagnostics(params)) if params.version == Some(2)
        ));
        let malformed = Notification::new(PublishDiagnostics::METHOD.into(), ());
        assert!(notification_event(malformed).is_none());
    }

    #[test]
    fn the_end_of_a_server_is_described_with_its_last_error_output() {
        let stderr = [
            "first".to_owned(),
            "panicked: boom".to_owned(),
            " ".to_owned(),
        ];
        assert_eq!(
            describe_end(None, Some(TaskOutcome::Exited(101)), None, &stderr),
            "exited with status 101; its last error output was: panicked: boom"
        );
        assert_eq!(
            describe_end(None, Some(TaskOutcome::Signalled(9)), None, &[]),
            "was ended by signal 9"
        );
        assert_eq!(
            describe_end(None, None, None, &[]),
            "closed its output and was stopped"
        );
        let input = "closed its input (Broken pipe) and was stopped";
        assert_eq!(describe_end(None, None, Some(input.into()), &[]), input);
        assert_eq!(
            describe_end(None, Some(TaskOutcome::Exited(3)), Some(input.into()), &[]),
            "exited with status 3",
            "an exit seen by the reader wins"
        );
        assert_eq!(
            describe_end(
                Some("sent an invalid message (bad)".into()),
                Some(TaskOutcome::Exited(0)),
                None,
                &[]
            ),
            "sent an invalid message (bad) and was stopped"
        );
    }
}
