//! Talks the Debug Adapter Protocol with an adapter that runs beside the files of a
//! project.

use std::{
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
    work::{Link, Lost, Never, Work},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::framing;

#[cfg(feature = "window")]
mod client;

#[cfg(feature = "window")]
pub use ::dap::{base_message::Sendable, events, requests, responses, types};
#[cfg(feature = "window")]
pub use client::{Client, message, request};

/// How long an adapter may still take to end when the window has let go of it.
const GRACE: Duration = Duration::from_secs(2);

/// Runs an adapter until its connection closes. When the window lets go of it, it may
/// still do what it was asked last.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunAdapter(pub ProcessSpec);

/// What an adapter gets from the window.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Order {
    /// A request of the protocol, as `request` makes it.
    Ask(#[serde(with = "retrowork_host::json")] Value),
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
    /// A message of the protocol, which `message` reads. The frames of a stack name their
    /// source only if it is a file there.
    Message(#[serde(with = "retrowork_host::json")] Value),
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
            Ok(Order::Ask(request)) => framing::write(&mut input, &request)?,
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

/// Tells the messages of an adapter until its output ends. `is_source` says whether a
/// path is that of a file.
fn read_messages(
    mut output: BufReader<impl Read>,
    is_source: impl Fn(&str) -> bool,
    link: &Link<Order, Said>,
) -> io::Result<()> {
    while let Some(mut message) = framing::read::<Value>(&mut output)? {
        // A program can name the sources of the computer that built it.
        if message["type"] == "response"
            && message["command"] == "stackTrace"
            && let Some(frames) = message.pointer_mut("/body/stackFrames")
        {
            let frames = frames.as_array_mut().into_iter().flatten();
            let sources = frames.filter_map(|frame| frame.get_mut("source")?.as_object_mut());
            for source in sources {
                let path = source.get("path").and_then(Value::as_str);
                if path.is_some_and(|path| !is_source(path)) {
                    source.remove("path");
                }
            }
        }
        link.tell(Said::Message(message));
    }
    Ok(())
}
