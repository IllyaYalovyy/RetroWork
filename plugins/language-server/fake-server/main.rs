//! A scripted language server for the tests of the Language Servers module.
//!
//! It appends every message it receives to the file given with `--log`, one
//! JSON object per line with its process id added as `pid`, and answers like
//! a minimal server:
//!
//! - `initialize` with full text synchronization, `shutdown` with `null`, and
//!   `exit` by exiting with 0 after `shutdown` was answered, 1 otherwise;
//! - `fake/echo` with its parameters;
//! - `fake/held` only when the next `textDocument/didOpen`, `didChange` or
//!   `didClose` arrives, with that message's version. Cancellation is logged
//!   but does not answer.
//!
//! Options change that behaviour:
//!
//! - `--refuse`: answer `initialize` with an error;
//! - `--silent`: never answer `initialize`;
//! - `--no-sync`: ask for no document text;
//! - `--open-close-only`: ask for `didOpen` and `didClose` but no changes;
//! - `--crash-on-change`: exit with status 3 at the first change, after an
//!   error line;
//! - `--pause-reading MS`: stop reading for MS milliseconds after `initialized`;
//! - `--garbage`: write a malformed message after `initialized`;
//! - `--talk`: after `initialized`, show an error message and ask the client
//!   for its configuration;
//! - `--jam FILE`: after `initialized`, stop reading; once FILE exists, ask
//!   the client for its configuration and wait to be killed;
//! - `--slow-shutdown MS`: answer `shutdown` MS milliseconds later while
//!   still reading, and log `{"answered":"shutdown"}` when it does. An `exit`
//!   before that answer is logged as `{"early":"exit"}`;
//! - `--ignore-shutdown`: never answer `shutdown`;
//! - `--close-input-on-held`: after the first `fake/held`, replace this program
//!   with one that reads nothing and never exits: the process keeps its id and
//!   its output, and its input is closed;
//! - `--pid-file FILE`: write the process id to FILE at start.

use std::{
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
    pause_reading: Option<u64>,
    garbage: bool,
    talk: bool,
    jam: Option<String>,
    slow_shutdown: Option<u64>,
    ignore_shutdown: bool,
    close_input_on_held: bool,
    input_closed: bool,
    pid_file: Option<String>,
}

fn options() -> Options {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    let number = |value: Option<String>| value.and_then(|ms| ms.parse().ok());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--log" => options.log = args.next(),
            "--refuse" => options.refuse = true,
            "--silent" => options.silent = true,
            "--no-sync" => options.no_sync = true,
            "--open-close-only" => options.open_close_only = true,
            "--crash-on-change" => options.crash_on_change = true,
            "--pause-reading" => options.pause_reading = number(args.next()),
            "--garbage" => options.garbage = true,
            "--talk" => options.talk = true,
            "--jam" => options.jam = args.next(),
            "--slow-shutdown" => options.slow_shutdown = number(args.next()),
            "--ignore-shutdown" => options.ignore_shutdown = true,
            "--close-input-on-held" => options.close_input_on_held = true,
            "--input-closed" => options.input_closed = true,
            "--pid-file" => options.pid_file = args.next(),
            other => panic!("unknown option {other}"),
        }
    }
    options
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
    /// Writes the line, with this process's id, in one call, so a reader
    /// never sees half of it.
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

fn initialize_result(options: &Options) -> Value {
    let sync = if options.no_sync {
        json!(0)
    } else if options.open_close_only {
        json!({ "openClose": true, "change": 0 })
    } else {
        json!(1)
    };
    json!({ "capabilities": { "textDocumentSync": sync } })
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
    let shut_down = Arc::new(AtomicBool::new(false));
    while let Some(message) = Message::read(&mut input).expect("a valid message") {
        log.record(&serde_json::to_value(&message).unwrap());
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
                "fake/held" if options.close_input_on_held => close_input(),
                "fake/held" => held.push(request.id),
                _ => send(Response::new_err(
                    request.id,
                    ErrorCode::MethodNotFound as i32,
                    "unknown".into(),
                )),
            },
            Message::Notification(notification) => match notification.method.as_str() {
                "initialized" => {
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
                    if let Some(ms) = options.pause_reading {
                        std::thread::sleep(Duration::from_millis(ms));
                    }
                    if let Some(trigger) = &options.jam {
                        while !Path::new(trigger).exists() {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        send(configuration_request());
                        loop {
                            std::thread::sleep(Duration::from_secs(60));
                        }
                    }
                }
                "textDocument/didChange" if options.crash_on_change => {
                    eprintln!("fake server failure: crashed on change");
                    std::process::exit(3);
                }
                "textDocument/didOpen" | "textDocument/didChange" | "textDocument/didClose" => {
                    let version = notification.params["textDocument"]["version"].clone();
                    for id in held.drain(..) {
                        send(Response::new_ok(id, json!({ "version": version })));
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
            Message::Response(_) => {}
        }
    }
}
