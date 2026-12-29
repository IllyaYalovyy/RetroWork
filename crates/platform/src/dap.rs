//! Talks the Debug Adapter Protocol with an adapter that runs beside the files of a
//! project.

use std::{
    cell::Cell,
    collections::BTreeMap,
    io::{self, BufReader, BufWriter, Read, Write},
    sync::OnceLock,
    thread,
    time::Duration,
};

use crossbeam_channel::{Receiver, bounded, select};
use retrowork_host::{
    place::Place,
    task::{Process, ProcessSpec, TaskOutcome},
    work::{Link, Lost, Never, Told, Work},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    CommandContext, framing,
    host::{Host, Running},
};

pub use ::dap::{base_message::Sendable, events, requests, responses, types};

/// How long an adapter may still take to end when the window has let go of it.
const GRACE: Duration = Duration::from_secs(2);

/// Runs an adapter until its connection closes. When the window lets go of it, it may
/// still do what it was asked last.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunAdapter(pub ProcessSpec);

/// What an adapter gets from the window.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Order {
    /// A request of the protocol.
    Ask(#[serde(with = "retrowork_host::json")] Box<requests::Request>),
    /// The end, at once.
    Kill,
}

/// What the window hears of an adapter.
#[derive(Debug, Serialize, Deserialize)]
pub enum Said {
    /// It runs.
    Started {
        /// The id of its process.
        pid: u32,
        /// The variables that programs have there, for an adapter that gives a program
        /// only those that it is told.
        environment: BTreeMap<String, String>,
    },
    /// A message of the protocol. The frames of a stack name their source only if it is a
    /// file there.
    Message(#[serde(with = "retrowork_host::json")] Box<Sendable>),
}

impl Work for RunAdapter {
    const NAME: &'static str = "run a debug adapter";
    type Request = Order;
    type Event = Said;
    /// Why the connection closed, or why the adapter could not be started.
    type Answer = Result<String, String>;

    fn run(self, place: &Place, link: &Link<Order, Said>) -> Self::Answer {
        let Self(spec) = self;
        #[cfg(target_os = "linux")]
        let started = Process::start_debug_adapter(place, &spec);
        #[cfg(not(target_os = "linux"))]
        let started = Process::start(place, &spec);
        let (process, stdin, stdout) = started?;
        link.tell(Said::Started {
            pid: process.pid(),
            environment: environment(),
        });
        let is_source =
            |path: &str| !path.is_empty() && place.files().is_file(&spec.cwd.join(path));

        let failure = OnceLock::new();
        let (is_open, closed) = bounded::<Never>(0);
        let outcome = thread::scope(|scope| {
            let write = || {
                let written = write_requests(&process, stdin, link.requests(), &closed);
                if let Err(error) = written {
                    let _ = failure.set(format!("cannot write debugger request: {error}"));
                    process.stop_debugger();
                }
            };
            let writer = thread::Builder::new().name("dap-writer".into());
            if let Err(error) = writer.spawn_scoped(scope, write) {
                process.kill();
                return Err(format!("cannot start debugger writer: {error}"));
            }
            if let Err(error) = read_messages(BufReader::new(stdout), is_source, link) {
                let _ = failure.set(format!("invalid adapter output: {error}"));
                process.stop_debugger();
            }
            let outcome = process.finish_debugger();
            drop(is_open);
            Ok(outcome)
        })?;

        let reason = failure.into_inner().unwrap_or_else(|| match outcome {
            Some(TaskOutcome::Exited(code)) => format!("adapter exited with status {code}"),
            Some(TaskOutcome::Signalled(signal)) => format!("adapter died from signal {signal}"),
            _ => "adapter closed its output stream".into(),
        });
        let errors = process.stderr_tail(Duration::from_millis(100));
        Ok(match errors.last() {
            Some(line) => format!("{reason}: {line}"),
            None => reason,
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The variables of this program that are text.
fn environment() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// Writes what the window asks for until the adapter has ended or gets its end.
fn write_requests(
    process: &Process,
    input: impl Write,
    orders: &Receiver<Order>,
    closed: &Receiver<Never>,
) -> io::Result<()> {
    let mut input = BufWriter::new(input);
    loop {
        let order = select! {
            recv(orders) -> order => order,
            recv(closed) -> _ => return Ok(()),
        };
        match order {
            Ok(Order::Ask(request)) => write_request(&mut input, &request)?,
            Ok(Order::Kill) => break,
            Err(_) => {
                process.wait(GRACE);
                break;
            }
        }
    }
    process.stop_debugger();
    Ok(())
}

fn write_request(input: &mut impl Write, request: &requests::Request) -> io::Result<()> {
    // The type of the library has the number and the command, but not the word that tells
    // requests from other messages.
    let mut message = serde_json::to_value(request)?;
    message["type"] = json!("request");
    name_as_the_protocol(&mut message);
    // What is missing is not named. GDB 16 refuses a request with `null` as its arguments.
    if let Some(arguments) = message["arguments"].as_object_mut() {
        arguments.retain(|_, value| !value.is_null());
    } else if let Some(message) = message.as_object_mut() {
        message.remove("arguments");
    }
    framing::write(input, &message)
}

/// Gives the rules of line breakpoints in `request` the names of the protocol,
/// which the library's type does not have. An adapter leaves out unknown ones.
fn name_as_the_protocol(request: &mut Value) {
    let breakpoints = request.pointer_mut("/arguments/breakpoints");
    let breakpoints = breakpoints.and_then(Value::as_array_mut).into_iter();
    for breakpoint in breakpoints.flatten().filter_map(Value::as_object_mut) {
        for (name, known) in [
            ("hit_condition", "hitCondition"),
            ("log_message", "logMessage"),
        ] {
            if let Some(value) = breakpoint.remove(name) {
                breakpoint.insert(known.into(), value);
            }
        }
    }
}

/// Tells the messages of an adapter until its output ends. `is_source` says whether a
/// path is that of a file.
fn read_messages(
    mut output: BufReader<impl Read>,
    is_source: impl Fn(&str) -> bool,
    link: &Link<Order, Said>,
) -> io::Result<()> {
    while let Some(mut value) = framing::read::<Value>(&mut output)? {
        // The launch method is optional metadata. Keep the process
        // identity when an adapter sends an extension value here.
        if value.get("event").and_then(Value::as_str) == Some("process")
            && let Some(body) = value["body"].as_object_mut()
            && body.get("startMethod").is_some_and(|method| {
                serde_json::from_value::<types::ProcessEventStartMethod>(method.clone()).is_err()
            })
        {
            body.remove("startMethod");
        }
        // An adapter may send events outside this library's version.
        if let Ok(message) = serde_json::from_value::<::dap::base_message::BaseMessage>(value) {
            let mut message = message.message;
            // A program can name the sources of the computer that built it.
            if let Sendable::Response(response) = &mut message
                && let Some(responses::ResponseBody::StackTrace(stack)) = &mut response.body
            {
                let sources =
                    (stack.stack_frames.iter_mut()).filter_map(|frame| frame.source.as_mut());
                for source in sources {
                    source.path = source.path.take().filter(|path| is_source(path));
                }
            }
            link.tell(Said::Message(Box::new(message)));
        }
    }
    Ok(())
}

/// The window's connection to an adapter. Dropping it ends the adapter, which gets a
/// moment to do what it was asked last.
pub struct Client {
    running: Running<Order>,
    next: Cell<i64>,
}

impl Client {
    /// Starts an adapter. `told` is called with all that it says, last with the reason why
    /// the connection closed or why it could not be started.
    pub fn start(
        host: &Host,
        spec: ProcessSpec,
        told: impl FnMut(Told<Said, Result<String, String>>, &mut CommandContext<'_>) + 'static,
    ) -> Self {
        Self {
            running: host.start(RunAdapter(spec), told),
            next: Cell::new(1),
        }
    }

    /// Sends a request and returns the number that its response has. An adapter that has
    /// just ended gives no response, but the reason for its end is told after this.
    pub fn request(&self, command: requests::Command) -> Result<i64, String> {
        let seq = self.next.get();
        let request = requests::Request { seq, command };
        let is_sent = self.running.send(Order::Ask(Box::new(request)));
        if !is_sent && !self.running.is_running() {
            return Err("cannot send debugger request: the connection is closed".into());
        }
        self.next.set(seq + 1);
        Ok(seq)
    }

    /// Ends the adapter at once. The connection closes when it is cleaned up.
    pub fn stop(&self) {
        self.running.send(Order::Kill);
    }
}
