//! A scripted language server for the tests of the Language Servers module.
//!
//! It appends every message it receives to the file given with `--log`, one
//! JSON object per line with its process id added as `pid`, and answers like
//! a minimal server:
//!
//! - `initialize` with full text synchronization, `shutdown` with `null`, and
//!   `exit` by exiting with 0 after `shutdown` was answered, 1 otherwise;
//! - `fake/echo` with its parameters;
//! - `fake/stderr` by writing the supplied text to stderr and acknowledging it;
//! - `fake/reply` by releasing a deferred request with the supplied result or error;
//! - `fake/progress` by publishing a work-done update, then with `null`;
//! - `fake/semantic-refresh` by asking the client to refresh semantic tokens;
//! - `fake/held` only when the next `textDocument/didOpen`, `didChange` or
//!   `didClose` arrives, with that message's version. Cancellation is logged
//!   but does not answer;
//! - `fake/publish` by publishing its parameters as diagnostics, then with
//!   `null`;
//! - navigation and assistance requests with the value for that method in
//!   the `--answers` JSON file, or `null`;
//! - `codeAction/resolve` with the value for the title of the action in the value for
//!   that method;
//! - `workspace/executeCommand` with `null`, after the client has made the changes that
//!   the value for that method has under the name of the command, one after the other. A
//!   change that the client refuses ends the command with an error;
//! - `experimental/ssr` with the value for the `query` in the value for that
//!   method, or `null`.
//!
//! Options change that behaviour:
//!
//! - `--refuse`: answer `initialize` with an error;
//! - `--silent`: never answer `initialize`;
//! - `--capabilities JSON`: override the advertised navigation and assistance providers;
//! - `--no-sync`: ask for no document text;
//! - `--open-close-only`: ask for `didOpen` and `didClose` but no changes;
//! - `--crash-on-change`: exit with status 3 at the first change, after
//!   writing an error without a final newline;
//! - `--pause-reading FILE`: stop reading after `initialized` until FILE exists;
//! - `--garbage`: write a malformed message after `initialized`;
//! - `--talk`: after `initialized`, show an error message and ask the client
//!   for its configuration;
//! - `--jam FILE`: after `initialized`, stop reading; once FILE exists, ask
//!   the client for its configuration again and again and wait to be killed;
//! - `--slow-shutdown MS`: answer `shutdown` MS milliseconds later while
//!   still reading, and log `{"answered":"shutdown"}` when it does. An `exit`
//!   before that answer is logged as `{"early":"exit"}`;
//! - `--ignore-shutdown`: never answer `shutdown`;
//! - `--close-input-on-held`: after the first `fake/held`, replace this program
//!   with one that reads nothing and never exits: the process keeps its id and
//!   its output, and its input is closed;
//! - `--pid-file FILE`: check that any previous PID in FILE has been reaped,
//!   then write this process's PID;
//! - `--answers FILE`: the answers to navigation and assistance requests;
//! - `--defer-answers`: hold those answers like `fake/held`;
//! - `--keep-answers`: hold those answers until `fake/reply` releases them;
//! - `--hold-completion-resolve FILE`: defer completion resolution while
//!   FILE exists and release the answer on the next document change;
//! - `--progress-until FILE`: report work until FILE exists, checked on input;
//! - `--hold-definitions FILE`: hold definitions while FILE exists and send
//!   their late answers on cancellation;
//! - `--diagnose`: publish diagnostics for every opened or changed text, with
//!   its version: an error for each `bad` and a warning for each `meh`;
//! - `--utf32`: count columns in characters instead of UTF-16 units;
//! - `--pull`: answer `textDocument/diagnostic` with the diagnostics
//!   `--diagnose` would publish for the latest text of the document.

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, BufReader, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use lsp_server::{ErrorCode, Message, Notification, Request, RequestId, Response};
use serde_json::{Value, json};

#[derive(Default)]
struct Options {
    log: Option<String>,
    refuse: bool,
    silent: bool,
    no_sync: bool,
    open_close_only: bool,
    crash_on_change: bool,
    pause_reading: Option<String>,
    garbage: bool,
    talk: bool,
    jam: Option<String>,
    slow_shutdown: Option<u64>,
    ignore_shutdown: bool,
    close_input_on_held: bool,
    input_closed: bool,
    pid_file: Option<String>,
    answers: Option<String>,
    capabilities: Option<Value>,
    defer_answers: bool,
    keep_answers: bool,
    hold_completion_resolve: Option<String>,
    progress_until: Option<String>,
    hold_definitions: Option<String>,
    diagnose: bool,
    utf32: bool,
    pull: bool,
}

fn options() -> Options {
    let mut options = Options::default();
    let mut args = std::env::args();
    if args
        .next()
        .as_deref()
        .and_then(|name| Path::new(name).file_name())
        .is_some_and(|name| name == "rust-analyzer")
    {
        let answers = ".retrowork-e2e-answers.json";
        if Path::new(answers).is_file() {
            options.answers = Some(answers.into());
        } else {
            options.progress_until = Some(".retrowork-e2e-loaded".into());
            options.hold_definitions = Some(".retrowork-e2e-stall".into());
        }
    }
    let number = |value: Option<String>| value.and_then(|ms| ms.parse().ok());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--log" => options.log = args.next(),
            "--refuse" => options.refuse = true,
            "--silent" => options.silent = true,
            "--no-sync" => options.no_sync = true,
            "--open-close-only" => options.open_close_only = true,
            "--crash-on-change" => options.crash_on_change = true,
            "--pause-reading" => options.pause_reading = args.next(),
            "--garbage" => options.garbage = true,
            "--talk" => options.talk = true,
            "--jam" => options.jam = args.next(),
            "--slow-shutdown" => options.slow_shutdown = number(args.next()),
            "--ignore-shutdown" => options.ignore_shutdown = true,
            "--close-input-on-held" => options.close_input_on_held = true,
            "--input-closed" => options.input_closed = true,
            "--pid-file" => options.pid_file = args.next(),
            "--answers" => options.answers = args.next(),
            "--capabilities" => {
                options.capabilities = Some(serde_json::from_str(&args.next().unwrap()).unwrap());
            }
            "--defer-answers" => options.defer_answers = true,
            "--keep-answers" => options.keep_answers = true,
            "--hold-completion-resolve" => options.hold_completion_resolve = args.next(),
            "--progress-until" => options.progress_until = args.next(),
            "--hold-definitions" => options.hold_definitions = args.next(),
            "--diagnose" => options.diagnose = true,
            "--utf32" => options.utf32 = true,
            "--pull" => options.pull = true,
            other => panic!("unknown option {other}"),
        }
    }
    options
}

/// The requests answered from the `--answers` file.
const SCRIPTED: &[&str] = &[
    "textDocument/definition",
    "textDocument/declaration",
    "textDocument/typeDefinition",
    "textDocument/implementation",
    "textDocument/prepareCallHierarchy",
    "callHierarchy/incomingCalls",
    "callHierarchy/outgoingCalls",
    "workspace/symbol",
    "textDocument/references",
    "textDocument/documentHighlight",
    "textDocument/foldingRange",
    "textDocument/documentSymbol",
    "textDocument/inlayHint",
    "textDocument/completion",
    "completionItem/resolve",
    "textDocument/hover",
    "textDocument/signatureHelp",
    "textDocument/prepareRename",
    "textDocument/rename",
    "workspace/willRenameFiles",
    "textDocument/codeAction",
    "textDocument/formatting",
    "textDocument/rangeFormatting",
    "textDocument/semanticTokens/full",
];

const EXECUTE: &str = "workspace/executeCommand";

/// A command that runs: its request, and the changes that the client has yet to make.
type Command = (RequestId, Vec<Value>);

/// Asks for the next change of `command`, or ends it.
fn go_on(mut command: Command) -> Option<Command> {
    if command.1.is_empty() {
        send(Response::new_ok(command.0, Value::Null));
        return None;
    }
    let edit = command.1.remove(0);
    send(Request::new(
        RequestId::from("edit".to_owned()),
        "workspace/applyEdit".into(),
        json!({ "edit": edit }),
    ));
    Some(command)
}

fn send(message: impl Into<Message>) {
    let mut stdout = io::stdout().lock();
    message
        .into()
        .write(&mut stdout)
        .expect("write to the client");
}

/// Appends one JSON line to the log, if there is one.
#[derive(Clone)]
struct Log(Option<Arc<Mutex<File>>>);

impl Log {
    /// Writes the line, with this process's id, in one call, so lines of
    /// several processes never interleave. A reader can see a long line
    /// before all of it is written; only lines ending in a newline are whole.
    fn record(&self, entry: &Value) {
        if let Some(file) = &self.0 {
            let mut entry = entry.clone();
            entry["pid"] = json!(std::process::id());
            let line = format!("{entry}\n");
            file.lock().unwrap().write_all(line.as_bytes()).unwrap();
        }
    }
}

fn configuration_request() -> Request {
    Request::new(
        RequestId::from("probe".to_owned()),
        "workspace/configuration".into(),
        json!({ "items": [] }),
    )
}

fn progress(value: Value) {
    send(Notification::new(
        "$/progress".into(),
        json!({ "token": "index", "value": value }),
    ));
}

fn progress_created(response: &Response) -> bool {
    response.id == RequestId::from("progress".to_owned()) && response.response_result.is_ok()
}

fn initialize_result(options: &Options) -> Value {
    let sync = if options.no_sync {
        json!(0)
    } else if options.open_close_only {
        json!({ "openClose": true, "change": 0 })
    } else {
        json!(1)
    };
    let encoding = if options.utf32 { "utf-32" } else { "utf-16" };
    let mut capabilities = options.capabilities.clone().unwrap_or_else(|| {
        json!({
            "definitionProvider": true,
            "declarationProvider": true,
            "typeDefinitionProvider": true,
            "implementationProvider": true,
            "callHierarchyProvider": true,
            "workspaceSymbolProvider": true,
            "referencesProvider": true,
            "documentSymbolProvider": true,
            "completionProvider": {},
            "hoverProvider": true,
            "signatureHelpProvider": {},
            "renameProvider": true,
            "workspace": { "fileOperations": { "willRename": { "filters": [] } } },
            "codeActionProvider": { "codeActionKinds": ["quickfix", "refactor"] }
        })
    });
    if options.capabilities.is_none() && options.answers.is_some() {
        capabilities["documentFormattingProvider"] = json!(true);
        capabilities["documentRangeFormattingProvider"] = json!(true);
        if let Value::Object(commands) = navigation_answer(options, EXECUTE) {
            let names: Vec<_> = commands.keys().collect();
            capabilities["executeCommandProvider"] = json!({ "commands": names });
        }
        if !navigation_answer(options, "codeAction/resolve").is_null() {
            capabilities["codeActionProvider"]["resolveProvider"] = json!(true);
        }
        let actions = navigation_answer(options, "codeActionProvider");
        if !actions.is_null() {
            capabilities["codeActionProvider"] = actions;
        } else if navigation_answer(options, "organizeImports") == true {
            capabilities["codeActionProvider"] =
                json!({ "codeActionKinds": ["source.organizeImports"] });
        }
    }
    capabilities["textDocumentSync"] = sync;
    capabilities["positionEncoding"] = json!(encoding);
    if options.pull {
        capabilities["diagnosticProvider"] =
            json!({ "interFileDependencies": false, "workspaceDiagnostics": false });
    }
    json!({ "capabilities": capabilities })
}

/// The scripted answer to a navigation request.
fn navigation_answer(options: &Options, method: &str) -> Value {
    let answers = (options.answers.as_ref())
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    answers.get(method).cloned().unwrap_or(Value::Null)
}

/// Diagnostics for every `bad` (an error) and `meh` (a warning) in `text`.
fn diagnose(text: &str, utf32: bool) -> Vec<Value> {
    let mut diagnostics = Vec::new();
    for (line, content) in text.lines().enumerate() {
        for (word, severity) in [("bad", 1), ("meh", 2)] {
            for (byte, _) in content.match_indices(word) {
                let before = &content[..byte];
                let column = if utf32 {
                    before.chars().count()
                } else {
                    before.encode_utf16().count()
                };
                diagnostics.push(json!({
                    "range": {
                        "start": { "line": line, "character": column },
                        "end": { "line": line, "character": column + 3 },
                    },
                    "severity": severity,
                    "source": "fake-check",
                    "message": format!("`{word}` found"),
                }));
            }
        }
    }
    diagnostics
}

/// Becomes a program that holds the output open and never reads, keeping
/// this process id. Its input is `/dev/null`, so the client's pipe has no
/// reader left.
fn close_input() -> ! {
    use std::os::unix::process::CommandExt as _;
    let error = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--input-closed")
        .stdin(std::process::Stdio::null())
        .exec();
    panic!("cannot replace the fake server: {error}");
}

fn main() {
    let options = options();
    if options.input_closed {
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
    if let Some(path) = &options.pid_file {
        if let Ok(previous) = std::fs::read_to_string(path) {
            assert!(
                !std::path::Path::new(&format!("/proc/{previous}")).exists(),
                "previous server {previous} has not been reaped"
            );
        }
        std::fs::write(path, std::process::id().to_string()).unwrap();
    }
    let log = Log(options.log.as_ref().map(|path| {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open the log");
        Arc::new(Mutex::new(file))
    }));
    let mut input = BufReader::new(io::stdin().lock());
    let mut held: Vec<RequestId> = Vec::new();
    let mut deferred: Vec<(RequestId, String)> = Vec::new();
    let mut progress_active = false;
    let mut command: Option<Command> = None;
    let mut texts: HashMap<String, String> = HashMap::new();
    let shut_down = Arc::new(AtomicBool::new(false));
    while let Some(message) = Message::read(&mut input).expect("a valid message") {
        log.record(&serde_json::to_value(&message).unwrap());
        if progress_active
            && options
                .progress_until
                .as_deref()
                .is_some_and(|file| Path::new(file).exists())
        {
            progress(json!({ "kind": "end" }));
            progress_active = false;
        }
        match message {
            Message::Request(request) => match request.method.as_str() {
                "initialize" if options.silent => {}
                "initialize" if options.refuse => send(Response::new_err(
                    request.id,
                    ErrorCode::InternalError as i32,
                    "no workspace here".into(),
                )),
                "initialize" => send(Response::new_ok(request.id, initialize_result(&options))),
                "shutdown" if options.ignore_shutdown => {}
                "shutdown" => {
                    let delay = Duration::from_millis(options.slow_shutdown.unwrap_or(0));
                    let (log, shut_down) = (log.clone(), Arc::clone(&shut_down));
                    std::thread::spawn(move || {
                        std::thread::sleep(delay);
                        log.record(&json!({ "answered": "shutdown" }));
                        shut_down.store(true, Ordering::SeqCst);
                        send(Response::new_ok(request.id, Value::Null));
                    });
                }
                "fake/echo" => send(Response::new_ok(request.id, request.params)),
                "fake/stderr" => {
                    eprintln!("{}", request.params["text"].as_str().expect("stderr text"));
                    send(Response::new_ok(request.id, Value::Null));
                }
                "fake/reply" => {
                    let index = deferred
                        .iter()
                        .position(|(id, _)| json!(id) == request.params["id"])
                        .expect("a deferred request");
                    let (id, _) = deferred.remove(index);
                    if let Some(error) = request.params["error"].as_str() {
                        send(Response::new_err(
                            id,
                            request.params["errorCode"]
                                .as_i64()
                                .and_then(|code| i32::try_from(code).ok())
                                .unwrap_or(ErrorCode::RequestFailed as i32),
                            error.into(),
                        ));
                    } else {
                        send(Response::new_ok(id, request.params["result"].clone()));
                    }
                    send(Response::new_ok(request.id, Value::Null));
                }
                "fake/progress" => {
                    progress(request.params);
                    send(Response::new_ok(request.id, Value::Null));
                }
                "fake/server-status" => {
                    send(Notification::new("fake/status".into(), request.params));
                    send(Response::new_ok(request.id, Value::Null));
                }
                "fake/semantic-refresh" => {
                    send(Request::new(
                        RequestId::from("semantic-refresh".to_owned()),
                        "workspace/semanticTokens/refresh".into(),
                        (),
                    ));
                    send(Response::new_ok(request.id, Value::Null));
                }
                "fake/held" if options.close_input_on_held => close_input(),
                "fake/held" => held.push(request.id),
                "textDocument/diagnostic" => {
                    let uri = request.params["textDocument"]["uri"]
                        .as_str()
                        .unwrap_or_default();
                    let text = texts.get(uri).map_or("", String::as_str);
                    let items = diagnose(text, options.utf32);
                    send(Response::new_ok(
                        request.id,
                        json!({ "kind": "full", "items": items }),
                    ));
                }
                "fake/publish" => {
                    send(Notification::new(
                        "textDocument/publishDiagnostics".into(),
                        request.params,
                    ));
                    send(Response::new_ok(request.id, Value::Null));
                }
                "textDocument/definition"
                    if options
                        .hold_definitions
                        .as_deref()
                        .is_some_and(|file| Path::new(file).exists()) =>
                {
                    deferred.push((request.id, request.method));
                }
                "completionItem/resolve"
                    if options
                        .hold_completion_resolve
                        .as_deref()
                        .is_some_and(|file| Path::new(file).exists()) =>
                {
                    deferred.push((request.id, request.method));
                }
                "textDocument/formatting" | "textDocument/rangeFormatting" => {
                    let reply = navigation_answer(&options, &request.method);
                    if reply["hold"] == true {
                        deferred.push((request.id, request.method));
                    } else if let Some(error) = reply["error"].as_str() {
                        send(Response::new_err(
                            request.id,
                            ErrorCode::RequestFailed as i32,
                            error.into(),
                        ));
                    } else {
                        send(Response::new_ok(request.id, reply));
                    }
                }
                "codeAction/resolve" => {
                    let answers = navigation_answer(&options, &request.method);
                    let title = request.params["title"].as_str().unwrap_or_default();
                    send(Response::new_ok(request.id, &answers[title]));
                }
                EXECUTE => {
                    let answers = navigation_answer(&options, &request.method);
                    let name = request.params["command"].as_str().unwrap_or_default();
                    let edits = answers[name].as_array().cloned().unwrap_or_default();
                    command = go_on((request.id, edits));
                }
                "fake/edit" => {
                    let id = RequestId::from("unasked".to_owned());
                    send(Request::new(
                        id,
                        "workspace/applyEdit".into(),
                        request.params,
                    ));
                    send(Response::new_ok(request.id, Value::Null));
                }
                "experimental/ssr" => {
                    let answers = navigation_answer(&options, &request.method);
                    let query = request.params["query"].as_str().unwrap_or_default();
                    send(Response::new_ok(request.id, &answers[query]));
                }
                method
                    if SCRIPTED.contains(&method)
                        && (options.defer_answers || options.keep_answers) =>
                {
                    deferred.push((request.id, request.method));
                }
                method if SCRIPTED.contains(&method) => send(Response::new_ok(
                    request.id,
                    navigation_answer(&options, &request.method),
                )),
                _ => send(Response::new_err(
                    request.id,
                    ErrorCode::MethodNotFound as i32,
                    "unknown".into(),
                )),
            },
            Message::Notification(notification) => match notification.method.as_str() {
                "initialized" => {
                    if options.progress_until.is_some() {
                        eprintln!("fake server stderr for analysis");
                        send(Notification::new(
                            "$/logTrace".into(),
                            json!({
                                "message": "fake server trace for analysis",
                            }),
                        ));
                        send(Request::new(
                            RequestId::from("progress".to_owned()),
                            "window/workDoneProgress/create".into(),
                            json!({ "token": "index" }),
                        ));
                    }
                    if options.talk {
                        send(Notification::new(
                            "window/showMessage".into(),
                            json!({ "type": 1, "message": "fake trouble" }),
                        ));
                        send(configuration_request());
                    }
                    if options.garbage {
                        print!("nonsense\r\n\r\n");
                        io::stdout().flush().unwrap();
                    }
                    if let Some(resume) = &options.pause_reading {
                        while !Path::new(resume).exists() {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    if let Some(trigger) = &options.jam {
                        while !Path::new(trigger).exists() {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        let mut stdout = io::stdout().lock();
                        let request = Message::from(configuration_request());
                        while request.write(&mut stdout).is_ok() {}
                        loop {
                            std::thread::sleep(Duration::from_secs(60));
                        }
                    }
                }
                "textDocument/didChange" if options.crash_on_change => {
                    eprint!("fake server: handling change\nfake server failure: crashed on change");
                    std::process::exit(3);
                }
                "textDocument/didOpen" | "textDocument/didChange" | "textDocument/didClose" => {
                    let document = &notification.params["textDocument"];
                    let version = document["version"].clone();
                    for id in held.drain(..) {
                        send(Response::new_ok(id, json!({ "version": version })));
                    }
                    // These requests let tests release replies out of order.
                    for (id, method) in deferred.extract_if(.., |(_, method)| {
                        !options.keep_answers
                            && !matches!(
                                method.as_str(),
                                "textDocument/semanticTokens/full" | "textDocument/documentSymbol"
                            )
                    }) {
                        send(Response::new_ok(id, navigation_answer(&options, &method)));
                    }
                    let text = (document["text"].as_str())
                        .or_else(|| notification.params["contentChanges"][0]["text"].as_str());
                    if let (Some(uri), Some(text)) = (document["uri"].as_str(), text) {
                        texts.insert(uri.to_owned(), text.to_owned());
                    }
                    if let (true, Some(text)) = (options.diagnose, text) {
                        send(Notification::new(
                            "textDocument/publishDiagnostics".into(),
                            json!({
                                "uri": document["uri"],
                                "version": version,
                                "diagnostics": diagnose(text, options.utf32),
                            }),
                        ));
                    }
                }
                "$/cancelRequest" => {
                    let id = &notification.params["id"];
                    if let Some(index) = deferred.iter().position(|(key, method)| {
                        (options.hold_definitions.is_some() || method == "textDocument/formatting")
                            && json!(key) == *id
                    }) {
                        let (id, method) = deferred.remove(index);
                        let reply = navigation_answer(&options, &method);
                        let value = reply.get("late").cloned().unwrap_or(reply);
                        send(Response::new_ok(id.clone(), value));
                        log.record(&json!({ "lateReply": id }));
                    }
                }
                "exit" => {
                    let answered = shut_down.load(Ordering::SeqCst);
                    if !answered {
                        log.record(&json!({ "early": "exit" }));
                    }
                    std::process::exit(if answered { 0 } else { 1 });
                }
                _ => {}
            },
            Message::Response(response) if progress_created(&response) => {
                if options
                    .progress_until
                    .as_deref()
                    .is_some_and(|file| !Path::new(file).exists())
                {
                    progress(json!({ "kind": "begin", "title": "Indexing" }));
                    progress(
                        json!({ "kind": "report", "percentage": 42, "message": "workspace crates" }),
                    );
                    progress_active = true;
                }
            }
            Message::Response(response) if response.id == RequestId::from("edit".to_owned()) => {
                let answer = response.response_result.unwrap_or_default();
                command = command.take().and_then(|command| {
                    if answer["applied"] == true {
                        return go_on(command);
                    }
                    let reason = format!("change refused: {}", answer["failureReason"]);
                    let code = ErrorCode::RequestFailed as i32;
                    send(Response::new_err(command.0, code, reason));
                    None
                });
            }
            Message::Response(_) => {}
        }
    }
}
