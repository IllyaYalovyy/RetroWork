//! One language server process and the threads that carry its messages.
//!
//! The UI thread never touches the pipes. It queues messages for a writer
//! thread through a bounded channel and learns what the server said through
//! [`Event`]s, which a reader thread hands to a delivery callback.

use retrowork_platform::here;
use std::{
    io::{self, BufRead, BufReader, BufWriter},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use lsp_server::{ErrorCode, Message, Notification, RequestId, Response};
use lsp_types::{
    DidChangeTextDocumentParams, DidOpenTextDocumentParams, MessageType, ProgressParams,
    PublishDiagnosticsParams, ShowMessageParams, TextDocumentContentChangeEvent, TextDocumentItem,
    Uri, VersionedTextDocumentIdentifier,
    notification::{
        DidChangeTextDocument, DidOpenTextDocument, Exit, LogMessage, LogTrace, Notification as _,
        Progress, PublishDiagnostics, ShowMessage,
    },
    request::{Request as _, Shutdown, WorkDoneProgressCreate},
};
use retrowork_host::task::{Process, ProcessSpec, TaskOutcome};

use ropey::Rope;
use serde::Deserialize;

/// Messages waiting for the writer thread. A full queue refuses more, so a
/// server that stops reading cannot make the application grow without bound.
pub(crate) const QUEUE_CAPACITY: usize = 64;

/// How long a stopping server may take to exit before its process group is
/// killed.
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(2);

/// A message for the server. Document text travels as a rope snapshot and is
/// copied into the message on the writer thread, so the UI thread never
/// serializes a whole file.
pub(crate) enum Outgoing {
    Batch(Vec<Outgoing>),
    Message(Message),
    Open {
        uri: Uri,
        language: String,
        version: i32,
        text: Rope,
    },
    Change {
        uri: Uri,
        version: i32,
        text: Rope,
    },
}

impl Outgoing {
    fn write(self, stdin: &mut impl std::io::Write) -> std::io::Result<()> {
        let message = match self {
            Self::Batch(messages) => {
                for message in messages {
                    message.write(stdin)?;
                }
                return Ok(());
            }
            Self::Message(message) => message,
            Self::Open {
                uri,
                language,
                version,
                text,
            } => Notification::new(
                DidOpenTextDocument::METHOD.into(),
                DidOpenTextDocumentParams {
                    text_document: TextDocumentItem {
                        uri,
                        language_id: language,
                        version,
                        text: text.to_string(),
                    },
                },
            )
            .into(),
            Self::Change { uri, version, text } => Notification::new(
                DidChangeTextDocument::METHOD.into(),
                DidChangeTextDocumentParams {
                    text_document: VersionedTextDocumentIdentifier { uri, version },
                    content_changes: vec![TextDocumentContentChangeEvent {
                        range: None,
                        range_length: None,
                        text: text.to_string(),
                    }],
                },
            )
            .into(),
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

/// What a connection reports to the UI thread.
#[derive(Debug)]
pub(crate) enum Event {
    /// The server answered a request.
    Response(Response),
    /// The server asked to show a warning or an error to the user.
    Message { error: bool, text: String },
    /// The server published the diagnostics of a document.
    Diagnostics(PublishDiagnosticsParams),
    /// The writer caught up after the queue had been full.
    Drained,
    /// The next request deadline elapsed.
    Deadline,
    /// A work-done progress update from the server.
    Progress(ProgressParams),
    /// Rust analysis health and background work state.
    AnalyzerStatus(AnalyzerStatus),
    /// The server invalidated previously returned semantic tokens.
    SemanticRefresh,
    /// A server log or trace message, cut before delivery.
    Trace(String),
    /// The server's output ended and its process group was stopped. The text
    /// says how it ended, with its last error output.
    Exited { reason: String, stderr: Vec<String> },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AnalyzerHealth {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AnalyzerStatus {
    pub health: AnalyzerHealth,
    pub quiescent: bool,
    pub message: Option<String>,
}

/// Why [`Connection::send`] did not queue a message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The server is not reading as fast as messages arrive.
    Full,
    /// The connection is ending; [`Event::Exited`] says why.
    Closed,
}

/// A running server process.
///
/// Dropping a connection stops the server: it is asked to shut down and exit,
/// and its process group is killed [`STOP_GRACE`] later at the latest.
pub(crate) struct Connection {
    sender: Option<SyncSender<Outgoing>>,
    process: Process,
    /// Set when a message was refused because the queue was full.
    jammed: Arc<AtomicBool>,
    timer: Arc<Timer>,
}

impl Connection {
    /// Starts `spec`, queues `initialize` as its first message and starts the
    /// threads that serve it. The timer wakes the UI at the initialization deadline.
    pub(crate) fn start(
        spec: &ProcessSpec,
        initialize: Message,
        timeout: Duration,
        deliver: impl Fn(Event) + Clone + Send + 'static,
    ) -> Result<Self, String> {
        let (process, stdin, stdout) = Process::start(&here(), spec)?;
        let (sender, queue) = mpsc::sync_channel::<Outgoing>(QUEUE_CAPACITY);
        sender
            .try_send(Outgoing::Message(initialize))
            .expect("a new queue has room");
        let jammed = Arc::new(AtomicBool::new(false));
        let input_ended = Arc::new(Mutex::new(None));
        let timer = Arc::new(Timer::default());
        timer.arm(Some(Instant::now() + timeout));
        let threads = [
            spawn("language-server-writer", {
                let jammed = Arc::clone(&jammed);
                let input_ended = Arc::clone(&input_ended);
                let process = process.clone();
                let deliver = deliver.clone();
                move || {
                    let mut stdin = BufWriter::new(stdin);
                    for outgoing in queue {
                        if let Err(error) = outgoing.write(&mut stdin) {
                            end_input(&process, &input_ended, &error);
                            break;
                        }
                        if jammed.swap(false, Ordering::AcqRel) {
                            deliver(Event::Drained);
                        }
                    }
                }
            }),
            spawn("language-server-reader", {
                let replies = sender.clone();
                let process = process.clone();
                let deliver = deliver.clone();
                move || {
                    let stopped = read_messages(BufReader::new(stdout), &replies, &deliver);
                    drop(replies);
                    let outcome = process.wait(STOP_GRACE);
                    process.kill();
                    let input = lock(&input_ended).take();
                    // Let the stderr reader drain buffered bytes after exit.
                    // A descendant outside the group can still hold the pipe open.
                    let stderr = process.stderr_tail(STOP_GRACE);
                    deliver(Event::Exited {
                        reason: describe_end(stopped, outcome, input, &stderr),
                        stderr,
                    });
                }
            }),
            spawn("language-server-timer", {
                let timer = Arc::clone(&timer);
                move || timer.run(|| deliver(Event::Deadline))
            }),
        ];
        if let Some(error) = threads.into_iter().find_map(Result::err) {
            timer.close();
            process.kill();
            return Err(format!(
                "cannot start a thread for `{}`: {error}",
                spec.program
            ));
        }
        Ok(Self {
            sender: Some(sender),
            process,
            jammed,
            timer,
        })
    }

    /// Schedules the earliest outstanding deadline, or parks the timer.
    pub(crate) fn set_deadline(&self, deadline: Option<Instant>) {
        self.timer.arm(deadline);
    }

    /// Copies the bounded error output read so far.
    pub(crate) fn stderr(&self) -> Vec<String> {
        self.process.stderr_snapshot()
    }

    /// Queues `message` without waiting. A full queue delivers
    /// [`Event::Drained`] once the writer has caught up.
    pub(crate) fn send(&self, message: Outgoing) -> Result<(), Refused> {
        let sender = self.sender.as_ref().ok_or(Refused::Closed)?;
        sender.try_send(message).map_err(|error| match error {
            TrySendError::Full(_) => {
                self.jammed.store(true, Ordering::Release);
                Refused::Full
            }
            TrySendError::Disconnected(_) => Refused::Closed,
        })
    }

    /// Asks the server to shut down; the reader sends `exit` once the server
    /// has answered. Kills the process group once the server has exited or
    /// [`STOP_GRACE`] has passed, also if it never answers. Returns at once.
    fn stop(&mut self) {
        let shutdown = lsp_server::Request::new(shutdown_id(), Shutdown::METHOD.into(), ());
        let asked = self.send(Outgoing::Message(shutdown.into())).is_ok();
        self.sender.take();
        if !asked {
            // The server is not reading; nothing gentler will reach it.
            self.process.kill();
            return;
        }
        // The application may exit before the stopper thread has reaped it.
        self.process.release_tools();
        let process = self.process.clone();
        let stopper = spawn("language-server-stop", move || {
            process.wait(STOP_GRACE);
            process.kill();
        });
        if stopper.is_err() {
            self.process.kill();
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.timer.close();
        self.stop();
    }
}

/// A single timer per process. Replacing its deadline does not queue work.
#[derive(Default)]
struct Timer {
    state: Mutex<(Option<Instant>, bool)>,
    changed: Condvar,
}

impl Timer {
    fn arm(&self, deadline: Option<Instant>) {
        lock(&self.state).0 = deadline;
        self.changed.notify_one();
    }

    fn close(&self) {
        lock(&self.state).1 = true;
        self.changed.notify_one();
    }

    fn run(&self, expired: impl Fn()) {
        let mut state = lock(&self.state);
        while !state.1 {
            match state.0 {
                Some(deadline) if deadline <= Instant::now() => {
                    state.0 = None;
                    drop(state);
                    expired();
                    state = lock(&self.state);
                }
                Some(deadline) => {
                    (state, _) = self
                        .changed
                        .wait_timeout(state, deadline.saturating_duration_since(Instant::now()))
                        .unwrap_or_else(PoisonError::into_inner);
                }
                None => {
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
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

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    thread::Builder::new()
        .name(name.into())
        .spawn(work)
        .map(drop)
}

/// Reads messages until the output ends. Answers supported server requests,
/// sends `exit` once `shutdown` is
/// answered, and passes on other responses and messages meant for the user.
/// Returns why reading stopped early: a malformed message, or a request whose
/// answer did not fit in the queue, since the server would wait for it.
fn read_messages(
    mut output: impl BufRead,
    replies: &SyncSender<Outgoing>,
    deliver: &impl Fn(Event),
) -> Option<String> {
    loop {
        match read_message(&mut output) {
            Ok(Some(Message::Response(response))) if response.id == shutdown_id() => {
                let exit = Notification::new(Exit::METHOD.into(), ());
                // Without room for `exit`, the stop deadline ends the server.
                let _ = replies.try_send(Outgoing::Message(exit.into()));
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
                if replies
                    .try_send(Outgoing::Message(response.into()))
                    .is_err()
                {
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
        .write(&mut bytes)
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

    #[test]
    fn an_overdeep_reply_fails_its_request_without_losing_the_next_frame() {
        let nested_frame = |depth: usize, id| {
            let text = serde_json::json!(r#"\"["#.repeat(256));
            frame(&format!(
                r#"{{"jsonrpc":"2.0","result":{}{text}{},"id":{id}}}"#,
                "[".repeat(depth),
                "]".repeat(depth),
            ))
        };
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
